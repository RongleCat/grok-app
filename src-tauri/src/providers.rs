//! Custom OpenAI-compatible providers → agent-readable config.toml under GROK_HOME.
//! Intentionally original implementation (not ported from other desktops).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::agent_home_config::{read_config_file, with_config_write_lock};
use crate::paths::{agent_config_toml, agent_home_dir, ensure_app_dirs};
use crate::provider_headers::{
    decode_extra_headers, encode_extra_headers_toml, normalize_extra_headers, EXTRA_HEADERS_KEY,
};

pub use crate::provider_headers::ProviderHeaderEntry;

#[cfg(test)]
mod config_tests;

/// One selectable request model under a custom provider channel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelEntry {
    /// Upstream request body model id.
    pub id: String,
    /// Composer chip / menu display label.
    pub name: String,
    /// Per-model context window (tokens). Missing → channel `context_window`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Per-model image-pixel capability. Missing → channel `app_supports_vision`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    /// Per-model video-input capability. Missing → unset (not a channel flag).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_video: Option<bool>,
    /// Per-model reasoning ladder. Empty → channel `app_efforts`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<ProviderEffortEntry>,
}

impl ProviderModelEntry {
    pub fn named(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            ..Default::default()
        }
    }
}

/// One selectable reasoning-effort option for a custom channel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderEffortEntry {
    /// Value passed to `--reasoning-effort` / upstream `reasoning_effort`.
    pub id: String,
    /// Composer display label (optional; falls back to id).
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProvider {
    pub id: String,
    /// Active request model (written to config `model = …`).
    pub model: String,
    pub base_url: String,
    pub name: String,
    pub has_api_key: bool,
    pub api_backend: String,
    /// `generic` writes a normal `[model.<id>]` relay. `grok_build_proxy`
    /// exposes the relay as Grok Build's native model catalog / chat proxy so
    /// the CLI can discover server-side capabilities from `/models`.
    #[serde(default = "default_provider_mode")]
    pub provider_mode: String,
    pub is_default: bool,
    /// Catalog of selectable models for this channel (App-managed).
    #[serde(default)]
    pub models: Vec<ProviderModelEntry>,
    /// Reasoning efforts for this channel (App-managed). Empty → App falls back to Grok 3.
    #[serde(default)]
    pub efforts: Vec<ProviderEffortEntry>,
    /// Optional per-channel context window (tokens). None → App falls back to
    /// the model catalog window, then `DEFAULT_CUSTOM_CONTEXT_WINDOW`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// When true, treat `base_url` as a complete root path and never auto-append `/v1`.
    /// Default false preserves legacy OpenAI-compatible `/v1` normalization.
    #[serde(default)]
    pub base_url_full_path: bool,
    /// Extra instructions appended to the system prompt for this channel.
    ///
    /// Relays differ in what they need spelled out; this rides the CLI's
    /// `--rules` (append) rather than `--system-prompt-override` (replace), so
    /// the agent keeps its built-in prompt. Empty / unset = nothing appended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append_prompt: Option<String>,
    /// Explicit: this relay accepts image pixels (`image_url`). Combined with
    /// name/model heuristics in `models_aux` to decide text-only vs vision.
    #[serde(default)]
    pub supports_vision: bool,
    /// Extra HTTP headers written as Grok Build `extra_headers` (verbatim).
    #[serde(default)]
    pub extra_headers: Vec<ProviderHeaderEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertProviderInput {
    pub id: String,
    pub model: String,
    pub base_url: String,
    pub name: Option<String>,
    /// Empty / omitted = keep existing key on edit.
    pub api_key: Option<String>,
    pub api_backend: Option<String>,
    /// Explicit transport semantics. Never inferred from a provider hostname.
    pub provider_mode: Option<String>,
    pub set_as_default: Option<bool>,
    pub create_only: Option<bool>,
    /// Optional multi-model catalog; when omitted on edit, keep previous `app_models`.
    pub models: Option<Vec<ProviderModelEntry>>,
    /// Optional effort catalog; when omitted on edit, keep previous `app_efforts`.
    pub efforts: Option<Vec<ProviderEffortEntry>>,
    /// Context window (tokens). `Some(0)` clears; `Some(n>0)` sets;
    /// `None` keeps the existing value on edit. Written to TOML as a string.
    #[serde(default)]
    pub context_window: Option<u64>,
    /// Full-path base URL mode. `None` keeps previous flag on edit; create defaults false.
    #[serde(default)]
    pub base_url_full_path: Option<bool>,
    /// Appended system-prompt rules. `Some("")` clears; `None` keeps existing on edit.
    #[serde(default)]
    pub append_prompt: Option<String>,
    /// Explicit vision capability. `None` keeps previous flag on edit; create defaults false.
    #[serde(default)]
    pub supports_vision: Option<bool>,
    /// Extra request headers. `None` keeps existing on edit; `Some([])` clears.
    #[serde(default)]
    pub extra_headers: Option<Vec<ProviderHeaderEntry>>,
}

/// TOML field (ignored by Grok Build) storing JSON array of `{id,name}`.
const APP_MODELS_KEY: &str = "app_models";
/// TOML field (ignored by Grok Build) storing JSON array of `{id,name,isDefault}`.
const APP_EFFORTS_KEY: &str = "app_efforts";
/// Grok Build capability gate for forwarding `--reasoning-effort` to inference.
const SUPPORTS_REASONING_EFFORT_KEY: &str = "supports_reasoning_effort";
/// TOML field (ignored by Grok Build): when true, do not auto-append `/v1` to base_url.
const APP_BASE_URL_FULL_PATH_KEY: &str = "app_base_url_full_path";
/// TOML field (ignored by Grok Build): extra rules appended to the system prompt.
const APP_APPEND_PROMPT_KEY: &str = "app_append_prompt";
/// TOML field (ignored by Grok Build): relay accepts multimodal image_url.
const APP_SUPPORTS_VISION_KEY: &str = "app_supports_vision";
/// TOML field (ignored by Grok Build): relay transport semantics selected in App.
const APP_PROVIDER_MODE_KEY: &str = "app_provider_mode";
/// TOML field (ignored by Grok Build): this `[model.*]` section is one catalog
/// row of a generic channel, not a provider card. Value is the parent section id.
const APP_PARENT_PROVIDER_KEY: &str = "app_parent_provider";

pub const PROVIDER_MODE_GENERIC: &str = "generic";
pub const PROVIDER_MODE_GROK_BUILD_PROXY: &str = "grok_build_proxy";

fn default_provider_mode() -> String {
    PROVIDER_MODE_GENERIC.to_string()
}

pub fn normalize_provider_mode(raw: Option<&str>) -> String {
    match raw.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        PROVIDER_MODE_GROK_BUILD_PROXY => PROVIDER_MODE_GROK_BUILD_PROXY.to_string(),
        _ => PROVIDER_MODE_GENERIC.to_string(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvidersListResult {
    pub providers: Vec<CustomProvider>,
    pub default_model: Option<String>,
    /// `official` = built-in Grok OAuth / xAI path; `custom` = a config.toml model with base_url.
    pub active_source: String,
    /// When `active_source == "custom"`, the selected provider id.
    pub active_provider_id: Option<String>,
    pub config_path: String,
    pub agent_home: String,
    /// True when this call forced `session_data_mode` shared → independent so
    /// App-written agent-home `config.toml` is visible to the spawned agent (#557).
    #[serde(default)]
    pub switched_to_independent: bool,
}

/// Built-in model id used when routing back to official Grok Build / SuperGrok.
pub const OFFICIAL_DEFAULT_MODEL: &str = "grok";

/// Catalog model preferred for composer / official spawn when none is set.
pub const OFFICIAL_CATALOG_MODEL: &str = "grok-4.7";
/// Same model on faster Grok Build infrastructure. Twice the token price.
/// Not on the public xAI API — official catalog / spawn only, never relay presets.
pub const OFFICIAL_CATALOG_MODEL_FAST: &str = "grok-4.7-build-fast";
/// Previous official catalog id — still a valid official aux / spawn target.
pub const OFFICIAL_CATALOG_MODEL_46: &str = "grok-4.6";
/// Older official catalog id — still a valid official aux / spawn target.
pub const OFFICIAL_CATALOG_MODEL_LEGACY: &str = "grok-4.5";

pub fn is_official_catalog_model(id: &str) -> bool {
    matches!(
        id.trim(),
        OFFICIAL_CATALOG_MODEL
            | OFFICIAL_CATALOG_MODEL_FAST
            | OFFICIAL_CATALOG_MODEL_46
            | OFFICIAL_CATALOG_MODEL_LEGACY
    )
}

/// Which inference channel the agent should use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveRoute {
    /// Built-in xAI / SuperGrok (OIDC via auth.json).
    Official,
    /// OpenAI-compatible relay section id in config.toml (`[model.<id>]`).
    Custom { id: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPingResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub endpoint: String,
    pub status: Option<u16>,
    pub error: Option<String>,
}

/// Result of a per-model connection probe (mirrors ZCode's connectivity test):
/// sends one tiny non-streaming inference request and reports success = HTTP 2xx.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub endpoint: String,
    pub status: Option<u16>,
    /// `auth` | `model_not_found` | `rate_limit` | `server` | `network` | `timeout` | `unknown`
    pub error_kind: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteModelsResult {
    pub endpoint: String,
    pub models: Vec<RemoteModel>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RemoteModel {
    pub id: String,
    pub owned_by: Option<String>,
    /// Capability advertised by the live `/models` response. `None` means the
    /// endpoint did not make a claim, which must not be treated as supported.
    pub supports_backend_search: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_video: Option<bool>,
}

/// Process-only native Grok Build relay binding. Deliberately not Debug or
/// Serialize because it contains the provider key.
pub struct GrokBuildProxySpawn {
    pub base_url: String,
    pub models_url: String,
    pub api_key: String,
    pub model: String,
}

pub fn validate_grok_build_proxy_models(
    remote: &[RemoteModel],
    selected: &[ProviderModelEntry],
) -> Result<(), String> {
    if selected.is_empty() {
        return Err("grok_build_proxy requires at least one model".into());
    }
    let mut missing = Vec::new();
    let mut unsupported = Vec::new();
    for model in selected {
        let id = model.id.trim();
        if id.is_empty() {
            continue;
        }
        match remote.iter().find(|m| m.id == id) {
            None => missing.push(id.to_string()),
            Some(m) if m.supports_backend_search != Some(true) => unsupported.push(id.to_string()),
            Some(_) => {}
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "grok_build_proxy models missing from live /models: {}",
            missing.join(", ")
        ));
    }
    if !unsupported.is_empty() {
        return Err(format!(
            "grok_build_proxy requires supports_backend_search=true for: {}",
            unsupported.join(", ")
        ));
    }
    Ok(())
}

/// Parsed `[model.*]` section (shared with relay stream proxy).
#[derive(Debug, Clone)]
pub struct ModelSection {
    pub id: String,
    pub start: usize,
    pub end: usize,
    pub fields: std::collections::HashMap<String, String>,
}

type Section = ModelSection;

/// Unquote a TOML basic string written by [`quote`].
///
/// Must reverse `serde_json::to_string` escapes (`\"`, `\\`, …). A naive
/// strip of the outer quotes leaves `\"` in `app_models` / `app_efforts` JSON
/// so `serde_json::from_str` fails and the UI falls back to Grok defaults.
fn unquote(v: &str) -> String {
    let t = v.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        if let Ok(s) = serde_json::from_str::<String>(t) {
            return s;
        }
        // Fallback: strip quotes only (legacy / malformed values).
        return t[1..t.len() - 1].to_string();
    }
    if t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2 {
        return t[1..t.len() - 1].to_string();
    }
    t.to_string()
}

fn quote(v: &str) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| format!("\"{v}\""))
}

/// `[model.*]` keys Grok Build expects as bare TOML integers (not strings).
///
/// Writing `context_window = "1000000"` makes CLI reject the field
/// (`context_window invalid type: string`) and silently fall back to 200k.
/// See GitHub #538.
const TOML_INTEGER_FIELD_KEYS: &[&str] = &["context_window"];

/// Encode a `[model.*]` field value for agent-home `config.toml`.
///
/// Strings stay JSON-quoted; integer keys write bare digits so the CLI type
/// check matches native `~/.grok/config.toml` (CLI writes integers).
fn format_toml_field_value(key: &str, value: &str) -> String {
    if TOML_INTEGER_FIELD_KEYS.contains(&key) {
        let raw = unquote(value.trim());
        if let Ok(n) = raw.parse::<u64>() {
            return n.to_string();
        }
    }
    // CLI inline table — never JSON-quote (Grok would treat it as a string).
    if key == EXTRA_HEADERS_KEY {
        let raw = value.trim();
        if raw.starts_with('{') {
            return raw.to_string();
        }
    }
    // App-managed bool flags: write bare `true` / `false` when clearly boolean.
    if key == APP_BASE_URL_FULL_PATH_KEY || key == SUPPORTS_REASONING_EFFORT_KEY {
        let raw = unquote(value.trim());
        match raw.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => return "true".into(),
            "false" | "0" | "no" | "off" => return "false".into(),
            _ => {}
        }
    }
    quote(value)
}

/// Rewrite quoted integer fields (`context_window = "1000000"` → bare int).
/// Idempotent; preserves comments and non-matching lines.
pub(crate) fn repair_quoted_integer_fields(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            if let Some(eq) = trimmed.find('=') {
                let key = trimmed[..eq].trim();
                if TOML_INTEGER_FIELD_KEYS.contains(&key) {
                    let val = trimmed[eq + 1..].trim();
                    let bare = unquote(val);
                    if bare.parse::<u64>().is_ok()
                        && (val.starts_with('"') || val.starts_with('\''))
                    {
                        let indent_len = line.len() - line.trim_start().len();
                        let indent = &line[..indent_len];
                        out.push_str(indent);
                        out.push_str(key);
                        out.push_str(" = ");
                        out.push_str(&bare);
                        out.push('\n');
                        changed = true;
                        continue;
                    }
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if !changed {
        return text.to_string();
    }
    if text.ends_with('\n') {
        out
    } else {
        out.trim_end_matches('\n').to_string()
    }
}

/// Enable Grok Build's native effort forwarding for existing custom providers
/// that already expose effort choices in the App.
fn repair_reasoning_effort_support_fields(text: &mut String) {
    let sections = parse_model_sections(text);
    let mut insertions = Vec::new();
    for section in sections {
        if !is_custom(&section.fields)
            || section.fields.contains_key(SUPPORTS_REASONING_EFFORT_KEY)
            || decode_app_efforts(
                section
                    .fields
                    .get(APP_EFFORTS_KEY)
                    .map(std::string::String::as_str),
            )
            .is_empty()
        {
            continue;
        }

        let lines = config_lines(text);
        let index = (section.start + 1..section.end)
            .find(|&i| assignment_key_exact(lines[i].trim()) == Some(APP_EFFORTS_KEY))
            .map_or(section.end, |i| i + 1);
        insertions.push(index);
    }
    if insertions.is_empty() {
        return;
    }

    let mut lines: Vec<_> = config_lines(text).into_iter().map(str::to_owned).collect();
    for index in insertions.into_iter().rev() {
        lines.insert(index, format!("{SUPPORTS_REASONING_EFFORT_KEY} = true"));
    }
    let mut repaired = lines.join("\n");
    if text.ends_with('\n') {
        repaired.push('\n');
    }
    *text = repaired;
}

fn sanitize_id(raw: &str) -> Result<String, String> {
    let id = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    if id.is_empty() || !id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        return Err("provider id must start with a letter or digit".into());
    }
    Ok(id)
}

pub fn normalize_backend(v: Option<&str>) -> String {
    match v.unwrap_or("").trim() {
        "responses" => "responses".into(),
        "messages" => "messages".into(),
        _ => "chat_completions".into(),
    }
}

/// Parse App-managed boolean TOML string fields (`"true"` / `"1"` / …).
pub fn parse_app_bool_field(raw: Option<&str>) -> bool {
    match raw.map(str::trim).unwrap_or("") {
        "" => false,
        s => matches!(s.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"),
    }
}

/// Whether this provider section opts out of automatic `/v1` base_url repair.
pub fn base_url_full_path_from_fields(fields: &std::collections::HashMap<String, String>) -> bool {
    parse_app_bool_field(fields.get(APP_BASE_URL_FULL_PATH_KEY).map(|s| s.as_str()))
}

/// Whether the user marked this section as vision-capable.
pub fn supports_vision_from_fields(fields: &std::collections::HashMap<String, String>) -> bool {
    parse_app_bool_field(fields.get(APP_SUPPORTS_VISION_KEY).map(|s| s.as_str()))
}

/// Grok Build joins `{base_url}/chat/completions` (or `/responses`).
/// OpenAI-compatible relays almost always expect `…/v1` as the base.
/// Without it, requests hit `https://host/chat/completions` (404/HTML) and the
/// agent may retry for minutes with no user-visible progress.
///
/// When `full_path` is true (UI「完整路径」), only trim trailing slashes — used
/// for gateways that already expose a non-`/v1` root (e.g. Volcengine Ark
/// Coding Plan `…/api/coding` or `…/api/coding/v3`).
pub fn normalize_openai_base_url(raw: &str, api_backend: &str, full_path: bool) -> String {
    let mut base = raw.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return base;
    }
    if full_path {
        return base;
    }
    // Anthropic-style messages often use bare host or /v1 already; still prefer /v1.
    let lower = base.to_ascii_lowercase();
    let needs_v1 = matches!(
        api_backend,
        "chat_completions" | "responses" | "messages" | ""
    );
    if needs_v1
        && !lower.ends_with("/v1")
        && !lower.contains("/v1/")
        && !lower.ends_with("/chat/completions")
        && !lower.ends_with("/responses")
        && !lower.ends_with("/messages")
    {
        base.push_str("/v1");
    }
    base
}

/// One-shot repair: rewrite stored custom base_url values that omit /v1.
///
/// When the section is already pointed at the stream-sanitize loopback proxy,
/// normalize `app_upstream_base_url` instead of the local `base_url`.
pub fn repair_custom_base_urls() -> Result<bool, String> {
    edit_config(repair_base_urls_in_text).map(|(_, changed)| changed)
}

fn repair_base_urls_in_text(text: &mut String) -> Result<bool, String> {
    let sections = parse_model_sections(text);
    let mut changed = false;
    let mut out = text.clone();
    for s in sections {
        if !is_custom(&s.fields) {
            continue;
        }
        let backend = normalize_backend(s.fields.get("api_backend").map(|x| x.as_str()));
        // Full-path providers intentionally skip /v1 auto-repair.
        if base_url_full_path_from_fields(&s.fields) {
            continue;
        }
        let Some(old_base) = s.fields.get("base_url").cloned() else {
            continue;
        };
        let is_proxy = crate::relay_stream_proxy::is_local_sanitize_proxy_url(&old_base);
        let upstream_key = crate::relay_stream_proxy::APP_UPSTREAM_BASE_URL_KEY;
        if is_proxy {
            // Fix real upstream if it lost /v1; leave loopback base_url alone.
            let Some(old_up) = s.fields.get(upstream_key).cloned() else {
                continue;
            };
            let new_up = normalize_openai_base_url(&old_up, &backend, false);
            if new_up == old_up.trim().trim_end_matches('/') || new_up == old_up {
                continue;
            }
            out = rewrite_section_base_urls(&out, &s.id, &old_base, Some(&new_up))?;
            changed = true;
            tracing::info!(
                target: "providers",
                id = %s.id,
                "repaired app_upstream_base_url to include /v1"
            );
            continue;
        }
        let new = normalize_openai_base_url(&old_base, &backend, false);
        if new != old_base.trim().trim_end_matches('/') && new != old_base {
            let keep_up = s.fields.get(upstream_key).map(|x| x.as_str());
            out = rewrite_section_base_urls(&out, &s.id, &new, keep_up)?;
            changed = true;
            tracing::info!(
                target: "providers",
                id = %s.id,
                "repaired base_url to include /v1"
            );
        }
    }
    if changed {
        // Preserve [models].default
        let def = get_models_default(text);
        if let Some(d) = def {
            out = set_models_default(&out, &d);
        }
        *text = out;
    }
    Ok(changed)
}

/// Parse all `[model.*]` sections (for stream-proxy repair / lookup).
pub fn parse_model_sections_for_proxy(text: &str) -> Vec<ModelSection> {
    parse_model_sections(text)
}

/// Update `base_url` and optional `app_upstream_base_url` while keeping other fields.
pub fn rewrite_section_base_urls(
    text: &str,
    id: &str,
    cli_base: &str,
    upstream: Option<&str>,
) -> Result<String, String> {
    let sections = parse_model_sections(text);
    let Some(s) = sections.iter().find(|x| x.id == id) else {
        return Err(format!("provider `{id}` not found"));
    };
    let upstream_key = crate::relay_stream_proxy::APP_UPSTREAM_BASE_URL_KEY;
    // Stable-ish field order: known keys first, then the rest alphabetically.
    let preferred = [
        "model",
        "base_url",
        "name",
        "api_key",
        "api_backend",
        APP_MODELS_KEY,
        APP_EFFORTS_KEY,
        "context_window",
        upstream_key,
    ];
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut used = std::collections::HashSet::new();
    for k in preferred {
        if k == "base_url" {
            fields.push(("base_url".into(), cli_base.to_string()));
            used.insert("base_url".to_string());
            continue;
        }
        if k == upstream_key {
            if let Some(up) = upstream.map(str::trim).filter(|s| !s.is_empty()) {
                fields.push((upstream_key.into(), up.to_string()));
            }
            used.insert(upstream_key.to_string());
            continue;
        }
        if let Some(v) = s.fields.get(k) {
            if !v.is_empty() {
                fields.push((k.into(), v.clone()));
                used.insert(k.to_string());
            }
        }
    }
    let mut rest: Vec<_> = s
        .fields
        .iter()
        .filter(|(k, _)| !used.contains(k.as_str()) && *k != upstream_key)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    rest.sort_by(|a, b| a.0.cmp(&b.0));
    fields.extend(rest);
    if let Some(up) = upstream.map(str::trim).filter(|s| !s.is_empty()) {
        if !fields.iter().any(|(k, _)| k == upstream_key) {
            fields.push((upstream_key.into(), up.to_string()));
        }
    }
    let mut out = remove_section(text, id);
    out = append_section(&out, id, &fields);
    // Preserve [models].default if remove_section somehow touched it (it doesn't).
    Ok(out)
}

fn model_header(id: &str) -> String {
    if id
        .chars()
        .any(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
    {
        format!("[model.{}]", quote(id))
    } else {
        format!("[model.{id}]")
    }
}

fn parse_model_header_id(trimmed: &str) -> Option<String> {
    // Same header rules as the config writer (`[model.id] # note`, quoted ids
    // that contain `]`). `strip_suffix(']')` misses a trailing comment, so
    // remove + append would leave the old section (and its `app_append_prompt`)
    // in place and the save would look like it did not stick.
    let (is_array, name) = crate::agent_home_config::parse_table_header(trimmed)?;
    if is_array {
        return None;
    }
    let rest = name.strip_prefix("model.")?;
    Some(unquote(rest).trim().to_string()).filter(|s| !s.is_empty())
}

fn read_config() -> Result<String, String> {
    with_config_write_lock(|| read_config_file(&agent_config_toml()))
}

/// Serialize the entire read/modify/write with profile settings and sealed
/// snapshots. The callback edits only the supplied text. Auth, settings and
/// other config entry points must run after this non-reentrant lock is dropped.
fn edit_config<T>(
    edit: impl FnOnce(&mut String) -> Result<T, String>,
) -> Result<(String, T), String> {
    let path = agent_config_toml();
    with_config_write_lock(|| {
        crate::agent_home_config::check_independent_config(&path)?;
        let before = read_config_file(&path)?;
        let mut text = before.clone();
        let result = edit(&mut text)?;
        if text != before {
            write_text(&path, &text)?;
        }
        Ok((text, result))
    })
}

fn write_text(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(path, text).map_err(|e| e.to_string())
}

/// Split config text into lines for section indexing.
///
/// Must match [`remove_section`]: use `str::lines()` (not `split('\n')`).
/// `split('\n')` keeps a trailing empty element when the file ends with `\n`,
/// so `end = lines.len()` would be one past what `lines()` produces and panic
/// on `drain(start..end)`.
fn config_lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

fn parse_model_sections(text: &str) -> Vec<Section> {
    let lines = config_lines(text);
    let mut sections = Vec::new();
    let mut cur: Option<Section> = None;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if let Some(hid) = parse_model_header_id(trimmed) {
            if let Some(mut c) = cur.take() {
                c.end = i;
                sections.push(c);
            }
            cur = Some(Section {
                id: hid,
                start: i,
                end: lines.len(),
                fields: std::collections::HashMap::new(),
            });
            continue;
        }
        if trimmed.starts_with('[') {
            if let Some(mut c) = cur.take() {
                c.end = i;
                sections.push(c);
            }
            continue;
        }
        if let Some(ref mut c) = cur {
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(eq) = trimmed.find('=') {
                let key = trimmed[..eq].trim().to_string();
                let val = unquote(trimmed[eq + 1..].trim());
                c.fields.insert(key, val);
            }
        }
    }
    if let Some(c) = cur {
        sections.push(c);
    }
    sections
}

fn is_models_table_header(trimmed: &str) -> bool {
    matches!(
        crate::agent_home_config::parse_table_header(trimmed),
        Some((false, "models"))
    )
}

fn assignment_key_exact(trimmed: &str) -> Option<&str> {
    crate::agent_home_config::assignment_key(trimmed)
}

fn get_models_default(text: &str) -> Option<String> {
    let mut in_models = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if crate::agent_home_config::parse_table_header(trimmed).is_some() {
            in_models = is_models_table_header(trimmed);
            continue;
        }
        if !in_models || trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        // Exact key match — never starts_with("default") (would hit default_model).
        if assignment_key_exact(trimmed) == Some("default") {
            let eq = trimmed.find('=')?;
            return Some(unquote(trimmed[eq + 1..].trim()));
        }
    }
    None
}

fn set_models_default(text: &str, model_id: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(|s| s.to_string()).collect();
    let mut in_models = false;
    let mut models_start: Option<usize> = None;
    let line_val = format!("default = {}", quote(model_id));
    for i in 0..lines.len() {
        let trimmed = lines[i].trim().to_string();
        if crate::agent_home_config::parse_table_header(&trimmed).is_some() {
            if is_models_table_header(&trimmed) {
                in_models = true;
                models_start = Some(i);
            } else if in_models {
                lines.insert(i, line_val);
                return lines.join("\n");
            } else {
                in_models = false;
            }
            continue;
        }
        if in_models && assignment_key_exact(&trimmed) == Some("default") {
            lines[i] = line_val;
            return lines.join("\n");
        }
    }
    if let Some(start) = models_start {
        lines.insert(start + 1, line_val);
        return lines.join("\n");
    }
    let block = format!("\n[models]\ndefault = {}\n", quote(model_id));
    let base = text.trim_end();
    if base.is_empty() {
        block.trim_start().to_string()
    } else {
        format!("{base}{block}")
    }
}

fn remove_section(text: &str, id: &str) -> String {
    let sections = parse_model_sections(text);
    let Some(hit) = sections.iter().find(|s| s.id == id) else {
        return text.to_string();
    };
    // Same line basis as parse_model_sections (str::lines).
    let mut lines: Vec<String> = config_lines(text)
        .into_iter()
        .map(|s| s.to_string())
        .collect();
    let start = hit.start.min(lines.len());
    let end = hit.end.min(lines.len()).max(start);
    if start < end {
        lines.drain(start..end);
    }
    let joined = lines.join("\n");
    // collapse excess blank lines
    let mut out = String::new();
    let mut blanks = 0;
    for line in joined.lines() {
        if line.trim().is_empty() {
            blanks += 1;
            if blanks <= 2 {
                out.push('\n');
            }
        } else {
            blanks = 0;
            out.push_str(line);
            out.push('\n');
        }
    }
    // Preserve trailing newline if original file had one (common for config.toml).
    if text.ends_with('\n') && !out.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    out
}

fn append_section(text: &str, id: &str, fields: &[(String, String)]) -> String {
    let body = render_section_body(fields);
    let block = format!("\n{}\n{body}\n", model_header(id));
    let base = text.trim_end();
    if base.is_empty() {
        block.trim_start().to_string()
    } else {
        format!("{base}\n{block}")
    }
}

fn render_section_body(fields: &[(String, String)]) -> String {
    fields
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k} = {}", format_toml_field_value(k, v)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_section_block(id: &str, fields: &[(String, String)]) -> String {
    format!("{}\n{}", model_header(id), render_section_body(fields))
}

/// Replace `[model.<id>]` in place, or append it. A matching block is left
/// byte-for-byte so a second pass does not move comments or neighboring sections.
fn replace_or_append_section(text: &str, id: &str, fields: &[(String, String)]) -> String {
    let rendered = render_section_block(id, fields);
    let sections = parse_model_sections(text);
    let Some(hit) = sections.iter().find(|s| s.id == id) else {
        return append_section(text, id, fields);
    };
    let lines = config_lines(text);
    let existing = lines
        .get(hit.start..hit.end)
        .unwrap_or(&[])
        .join("\n")
        .trim_end()
        .to_string();
    if existing == rendered.trim_end() {
        return text.to_string();
    }
    let mut out_lines: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if i == hit.start {
            out_lines.extend(rendered.split('\n').map(str::to_string));
        }
        if i >= hit.start && i < hit.end {
            continue;
        }
        out_lines.push((*line).to_string());
    }
    let mut out = out_lines.join("\n");
    if text.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn stable_suffix(s: &str) -> String {
    let mut h: u32 = 2_166_136_261;
    for b in s.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16_777_619);
    }
    format!("{h:08x}")
}

/// TOML-bare slug for an upstream model id. Dots, slashes, and spaces become
/// `-`. Case is kept so `GLM-A` and `glm-a` do not share a section.
pub fn slug_model_id(model_id: &str) -> String {
    let mut raw = String::new();
    let mut prev_dash = false;
    for c in model_id.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            raw.push(c);
            prev_dash = c == '-';
        } else if !prev_dash && !raw.is_empty() {
            raw.push('-');
            prev_dash = true;
        }
    }
    let raw = raw.trim_matches('-');
    let raw = if raw.is_empty() { "model" } else { raw };
    const MAX: usize = 48;
    if raw.len() <= MAX {
        return raw.to_string();
    }
    let hash = stable_suffix(model_id);
    let keep = MAX.saturating_sub(7).min(raw.len());
    let mut end = keep;
    while end > 0 && raw.as_bytes()[end - 1] == b'-' {
        end -= 1;
    }
    if end == 0 {
        return format!("m-{}", &hash[..6]);
    }
    format!("{}-{}", &raw[..end], &hash[..6])
}

/// `[model.<providerId>__<slug>]` for one generic catalog row.
pub fn generic_model_section_id(provider_id: &str, model_id: &str) -> String {
    format!("{}__{}", provider_id.trim(), slug_model_id(model_id))
}

/// One generic catalog row and the TOML section `session/set_model` must name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericSectionBinding {
    pub section_id: String,
    pub model_id: String,
}

fn assign_generic_sections(
    provider_id: &str,
    models: &[ProviderModelEntry],
    foreign_ids: &std::collections::HashSet<String>,
    existing_by_model: &std::collections::HashMap<String, String>,
) -> Vec<GenericSectionBinding> {
    let mut used = foreign_ids.clone();
    let mut out = Vec::with_capacity(models.len());
    for model in models {
        if let Some(id) = existing_by_model.get(&model.id) {
            if !used.contains(id) {
                used.insert(id.clone());
                out.push(GenericSectionBinding {
                    section_id: id.clone(),
                    model_id: model.id.clone(),
                });
                continue;
            }
        }
        let base = generic_model_section_id(provider_id, &model.id);
        let mut candidate = base.clone();
        if used.contains(&candidate) {
            let mut n = 2u32;
            loop {
                candidate = format!("{base}-{n}");
                if !used.contains(&candidate) {
                    break;
                }
                n += 1;
                if n > 50 {
                    candidate = format!("{base}-{}", &stable_suffix(&model.id)[..6]);
                    break;
                }
            }
        }
        used.insert(candidate.clone());
        out.push(GenericSectionBinding {
            section_id: candidate,
            model_id: model.id.clone(),
        });
    }
    out
}

fn is_generic_parent(section: &Section) -> bool {
    if !is_custom(&section.fields) {
        return false;
    }
    if section
        .fields
        .get(APP_PARENT_PROVIDER_KEY)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
    {
        return false;
    }
    normalize_provider_mode(
        section
            .fields
            .get(APP_PROVIDER_MODE_KEY)
            .map(|s| s.as_str()),
    ) != PROVIDER_MODE_GROK_BUILD_PROXY
}

fn generic_child_fields(
    parent: &Section,
    model: &ProviderModelEntry,
    parent_id: &str,
) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    fields.push(("model".into(), model.id.clone()));
    if let Some(v) = parent.fields.get("base_url") {
        fields.push(("base_url".into(), v.clone()));
    }
    let display = model.name.trim();
    let display = if display.is_empty() {
        model.id.as_str()
    } else {
        display
    };
    fields.push(("name".into(), display.to_string()));
    if let Some(v) = parent.fields.get("api_key") {
        fields.push(("api_key".into(), v.clone()));
    }
    let backend = parent
        .fields
        .get("api_backend")
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "chat_completions".into());
    fields.push(("api_backend".into(), backend));
    let window = model.context_window.filter(|n| *n > 0).or_else(|| {
        parent
            .fields
            .get("context_window")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|n| *n > 0)
    });
    if let Some(n) = window {
        fields.push(("context_window".into(), n.to_string()));
    }
    if let Some(v) = parent
        .fields
        .get(EXTRA_HEADERS_KEY)
        .filter(|s| !s.trim().is_empty())
    {
        fields.push((EXTRA_HEADERS_KEY.into(), v.clone()));
    }
    if let Some(v) = parent.fields.get(SUPPORTS_REASONING_EFFORT_KEY) {
        fields.push((SUPPORTS_REASONING_EFFORT_KEY.into(), v.clone()));
    }
    fields.push((APP_PROVIDER_MODE_KEY.into(), PROVIDER_MODE_GENERIC.into()));
    fields.push((APP_PARENT_PROVIDER_KEY.into(), parent_id.to_string()));

    const MANAGED: &[&str] = &[
        "model",
        "base_url",
        "name",
        "api_key",
        "api_backend",
        "context_window",
        EXTRA_HEADERS_KEY,
        SUPPORTS_REASONING_EFFORT_KEY,
        APP_PROVIDER_MODE_KEY,
        APP_PARENT_PROVIDER_KEY,
        APP_MODELS_KEY,
        APP_EFFORTS_KEY,
        APP_APPEND_PROMPT_KEY,
        APP_SUPPORTS_VISION_KEY,
        APP_BASE_URL_FULL_PATH_KEY,
    ];
    let mut rest: Vec<(String, String)> = parent
        .fields
        .iter()
        .filter(|(k, v)| !v.is_empty() && !MANAGED.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    rest.sort_by(|a, b| a.0.cmp(&b.0));
    fields.extend(rest);
    fields
}

fn sync_parent_children(text: &str, parent_id: &str) -> String {
    let sections = parse_model_sections(text);
    let Some(parent) = sections.iter().find(|s| s.id == parent_id).cloned() else {
        return text.to_string();
    };
    let model_fallback = parent.fields.get("model").cloned().unwrap_or_default();
    let name_fallback = parent
        .fields
        .get("name")
        .cloned()
        .unwrap_or_else(|| parent_id.to_string());
    let models = decode_app_models(
        parent.fields.get(APP_MODELS_KEY).map(|s| s.as_str()),
        &model_fallback,
        &name_fallback,
    );
    if models.is_empty() {
        return text.to_string();
    }
    let children: Vec<Section> = sections
        .iter()
        .filter(|s| {
            s.fields
                .get(APP_PARENT_PROVIDER_KEY)
                .is_some_and(|p| p == parent_id)
        })
        .cloned()
        .collect();
    let foreign_ids: std::collections::HashSet<String> = sections
        .iter()
        .filter(|s| {
            !s.fields
                .get(APP_PARENT_PROVIDER_KEY)
                .is_some_and(|p| p == parent_id)
        })
        .map(|s| s.id.clone())
        .collect();
    let mut existing_by_model = std::collections::HashMap::new();
    for child in &children {
        if let Some(model_id) = child.fields.get("model").filter(|s| !s.is_empty()) {
            existing_by_model
                .entry(model_id.clone())
                .or_insert_with(|| child.id.clone());
        }
    }
    let assigned = assign_generic_sections(parent_id, &models, &foreign_ids, &existing_by_model);
    let keep: std::collections::HashSet<String> =
        assigned.iter().map(|b| b.section_id.clone()).collect();
    let mut text = text.to_string();
    for child in &children {
        if !keep.contains(&child.id) {
            text = remove_section(&text, &child.id);
        }
    }
    for binding in &assigned {
        let Some(model) = models.iter().find(|m| m.id == binding.model_id) else {
            continue;
        };
        let fields = generic_child_fields(&parent, model, parent_id);
        text = replace_or_append_section(&text, &binding.section_id, &fields);
    }
    text
}

fn drop_orphan_model_sections(text: &str) -> String {
    let sections = parse_model_sections(text);
    let parents: std::collections::HashSet<String> = sections
        .iter()
        .filter(|s| is_generic_parent(s))
        .map(|s| s.id.clone())
        .collect();
    let orphans: Vec<String> = sections
        .iter()
        .filter(|s| {
            s.fields
                .get(APP_PARENT_PROVIDER_KEY)
                .map(|p| !p.trim().is_empty() && !parents.contains(p.trim()))
                .unwrap_or(false)
        })
        .map(|s| s.id.clone())
        .collect();
    let mut text = text.to_string();
    for id in orphans {
        text = remove_section(&text, &id);
    }
    text
}

/// Give every generic catalog row its own `[model.<provider>__<slug>]` section.
///
/// The parent section stays the channel (settings, `[models].default`,
/// `app_models`). Child sections are what `session/set_model` names, so two
/// chats can send different upstream models without rewriting the shared
/// `model` field (#1337, #1394). Proxy channels are left alone. A second call
/// on an already-synced file returns the same text. Hand-written sections that
/// lack `app_parent_provider` are not rewritten.
pub fn sync_generic_model_sections_in_text(text: &str) -> String {
    let parent_ids: Vec<String> = parse_model_sections(text)
        .into_iter()
        .filter(is_generic_parent)
        .map(|s| s.id)
        .collect();
    let mut text = text.to_string();
    for id in parent_ids {
        text = sync_parent_children(&text, &id);
    }
    drop_orphan_model_sections(&text)
}

fn generic_sections_for_provider(text: &str, provider_id: &str) -> Vec<GenericSectionBinding> {
    parse_model_sections(text)
        .into_iter()
        .filter(|s| {
            s.fields
                .get(APP_PARENT_PROVIDER_KEY)
                .is_some_and(|p| p == provider_id)
        })
        .filter_map(|s| {
            let model_id = s.fields.get("model")?.trim();
            if model_id.is_empty() {
                return None;
            }
            Some(GenericSectionBinding {
                section_id: s.id,
                model_id: model_id.to_string(),
            })
        })
        .collect()
}

fn is_custom(fields: &std::collections::HashMap<String, String>) -> bool {
    fields
        .get("base_url")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

fn encode_app_models(models: &[ProviderModelEntry]) -> String {
    serde_json::to_string(models).unwrap_or_else(|_| "[]".into())
}

/// Normalize a models catalog; drop empty ids; default blank names to id.
pub fn normalize_provider_models(models: &[ProviderModelEntry]) -> Vec<ProviderModelEntry> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for m in models {
        let id = m.id.trim().to_string();
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let name = m.name.trim();
        out.push(ProviderModelEntry {
            name: if name.is_empty() {
                id.clone()
            } else {
                name.to_string()
            },
            id,
            context_window: m.context_window.filter(|n| *n > 0),
            supports_vision: m.supports_vision,
            supports_video: m.supports_video,
            efforts: normalize_provider_efforts(&m.efforts),
        });
    }
    out
}

fn decode_app_models(
    raw: Option<&str>,
    fallback_model: &str,
    fallback_display: &str,
) -> Vec<ProviderModelEntry> {
    if let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(list) = serde_json::from_str::<Vec<ProviderModelEntry>>(s) {
            let cleaned = normalize_provider_models(&list);
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
    }
    let id = fallback_model.trim();
    if id.is_empty() {
        return Vec::new();
    }
    let name = fallback_display.trim();
    vec![ProviderModelEntry::named(
        id,
        if name.is_empty() { id } else { name },
    )]
}

/// Ensure `active_model` is in `models`; pick first when missing.
fn resolve_active_model(models: &[ProviderModelEntry], preferred: &str) -> String {
    let pref = preferred.trim();
    if !pref.is_empty() && models.iter().any(|m| m.id == pref) {
        return pref.to_string();
    }
    models
        .first()
        .map(|m| m.id.clone())
        .unwrap_or_else(|| pref.to_string())
}

fn encode_app_efforts(efforts: &[ProviderEffortEntry]) -> String {
    serde_json::to_string(efforts).unwrap_or_else(|_| "[]".into())
}

/// Normalize efforts: unique ids, blank names → id.
pub fn normalize_provider_efforts(efforts: &[ProviderEffortEntry]) -> Vec<ProviderEffortEntry> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut any_default = false;
    for e in efforts {
        let id = e.id.trim().to_string();
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let name = e.name.trim();
        let is_default = e.is_default && !any_default;
        if is_default {
            any_default = true;
        }
        out.push(ProviderEffortEntry {
            name: if name.is_empty() {
                id.clone()
            } else {
                name.to_string()
            },
            id,
            is_default,
        });
    }
    out
}

fn decode_app_efforts(raw: Option<&str>) -> Vec<ProviderEffortEntry> {
    if let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(list) = serde_json::from_str::<Vec<ProviderEffortEntry>>(s) {
            return normalize_provider_efforts(&list);
        }
    }
    Vec::new()
}

fn ensure_agent_home() -> Result<PathBuf, String> {
    ensure_app_dirs().map_err(|e| e.to_string())?;
    let home = agent_home_dir();
    fs::create_dir_all(&home).map_err(|e| e.to_string())?;
    Ok(home)
}

/// Migrate legacy single-slot secrets.relay_* into config.toml once.
pub fn maybe_migrate_legacy_relay(
    relay_base: Option<&str>,
    relay_key: Option<&str>,
    default_model: Option<&str>,
) -> Result<(), String> {
    let base = relay_base.map(str::trim).filter(|s| !s.is_empty());
    let key = relay_key.map(str::trim).filter(|s| !s.is_empty());
    let (Some(base), Some(key)) = (base, key) else {
        return Ok(());
    };
    let model = default_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(OFFICIAL_CATALOG_MODEL);
    let input = UpsertProviderInput {
        id: "relay".into(),
        model: model.into(),
        base_url: base.into(),
        name: Some("Imported relay".into()),
        api_key: Some(key.into()),
        api_backend: Some("responses".into()),
        provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
        set_as_default: Some(true),
        create_only: Some(true),
        models: None,
        efforts: None,
        context_window: None,
        base_url_full_path: None,
        append_prompt: None,
        supports_vision: None,
        extra_headers: None,
    };
    let port = prepare_sanitize_port(&input, true)?;
    let (_, imported) = edit_providers(|text| {
        if !provider_list_from_config(text).providers.is_empty() {
            return Ok(false);
        }
        upsert_in_text(text, input, port)?;
        Ok(true)
    })?;
    if imported {
        crate::account::clear_agent_home_auth();
        ensure_independent_for_custom_route();
    }
    Ok(())
}

/// Cap CLI transport retries for flaky custom relays / 中转.
/// Host circuit-breaks at [`crate::acp_client::HOST_PROVIDER_MAX_RETRIES`].
pub const PROVIDER_MAX_RETRIES: u32 = 12;

/// Ensure `[models] max_retries` is at least [`PROVIDER_MAX_RETRIES`].
/// Never *lower* a user-raised value; only bump when missing or too small.
pub fn ensure_models_retry_cap() -> Result<(), String> {
    let _ = ensure_agent_home()?;
    edit_config(|text| {
        let current = read_models_u32_field(text, "max_retries");
        if current.is_none_or(|n| n < PROVIDER_MAX_RETRIES) {
            *text = set_models_u32_field(text, "max_retries", PROVIDER_MAX_RETRIES);
        }
        Ok(())
    })?;
    Ok(())
}

/// Read a u32 field under `[models]` if present (not under `[models.*]`).
fn read_models_u32_field(text: &str, key: &str) -> Option<u32> {
    let mut in_models = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if crate::agent_home_config::parse_table_header(trimmed).is_some() {
            // Only the root `[models]` table — not `[models.foo]` sections.
            in_models = is_models_table_header(trimmed);
            continue;
        }
        if !in_models {
            continue;
        }
        if assignment_key_exact(trimmed) != Some(key) {
            continue;
        }
        let eq = trimmed.find('=')?;
        let raw = trimmed[eq + 1..]
            .trim()
            .trim_matches('"')
            .trim_matches('\'');
        if let Ok(n) = raw.parse::<u32>() {
            return Some(n);
        }
    }
    None
}

fn set_models_u32_field(text: &str, key: &str, value: u32) -> String {
    let mut lines: Vec<String> = text.lines().map(|s| s.to_string()).collect();
    let mut in_models = false;
    let mut models_start: Option<usize> = None;
    let line_val = format!("{key} = {value}");
    for i in 0..lines.len() {
        let trimmed = lines[i].trim().to_string();
        if crate::agent_home_config::parse_table_header(&trimmed).is_some() {
            if is_models_table_header(&trimmed) {
                in_models = true;
                models_start = Some(i);
            } else if in_models {
                lines.insert(i, line_val);
                return lines.join("\n");
            } else {
                in_models = false;
            }
            continue;
        }
        // Exact key match — never starts_with(key) (would hit max_retries_extra).
        if in_models && assignment_key_exact(&trimmed) == Some(key) {
            lines[i] = line_val;
            return lines.join("\n");
        }
    }
    if let Some(start) = models_start {
        lines.insert(start + 1, line_val);
        return lines.join("\n");
    }
    let block = format!("\n[models]\n{key} = {value}\n");
    let base = text.trim_end();
    if base.is_empty() {
        block.trim_start().to_string()
    } else {
        format!("{base}{block}")
    }
}

/// If agent-home `[models].allowed_models` already exists, add every custom
/// section id those patterns do not cover. Never creates the key, and never
/// reads or writes shared `~/.grok` — the path is always App `agent-home`.
pub fn ensure_custom_ids_in_allowed_models() -> Result<(), String> {
    let _ = ensure_agent_home()?;
    edit_config(|text| {
        include_custom_ids(text);
        Ok(())
    })?;
    Ok(())
}

fn include_custom_ids(text: &mut String) {
    if let Some(next) = union_custom_ids_into_allowed_models(text, &custom_section_ids(text)) {
        *text = next;
    }
}

fn custom_section_ids(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = parse_model_sections(text)
        .into_iter()
        .filter(|section| is_custom(&section.fields))
        .map(|section| section.id)
        .filter(|id| !id.is_empty())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// `Some(rewritten)` when the existing allowlist gained ids.
/// `None` when the key is absent, already covers every id, or the value is
/// not a string array we can rewrite without guessing.
pub(crate) fn union_custom_ids_into_allowed_models(text: &str, ids: &[String]) -> Option<String> {
    let (start, end) = allowed_models_array_span(text)?;
    let patterns = parse_toml_string_array(&text[start..end])?;
    let mut missing: Vec<String> = ids
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .filter(|id| {
            !patterns
                .iter()
                .any(|pattern| allowed_model_pattern_covers(pattern, id))
        })
        .map(str::to_string)
        .collect();
    missing.sort();
    missing.dedup();
    if missing.is_empty() {
        return None;
    }
    let mut combined = patterns;
    combined.extend(missing);
    let rendered = render_toml_string_array(&combined);
    let mut out = String::with_capacity(text.len() + rendered.len());
    out.push_str(&text[..start]);
    out.push_str(&rendered);
    out.push_str(&text[end..]);
    Some(out)
}

fn render_toml_string_array(items: &[String]) -> String {
    let body = items
        .iter()
        .map(|item| quote(item))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{body}]")
}

/// Full-string glob: `*` is any run (including empty), `?` is one byte.
fn allowed_model_pattern_covers(pattern: &str, id: &str) -> bool {
    fn rec(pat: &[u8], text: &[u8]) -> bool {
        let mut pi = 0;
        let mut ti = 0;
        while pi < pat.len() {
            if pat[pi] == b'*' {
                if rec(&pat[pi + 1..], &text[ti..]) {
                    return true;
                }
                if ti >= text.len() {
                    return false;
                }
                ti += 1;
                continue;
            }
            if ti >= text.len() {
                return false;
            }
            if pat[pi] != b'?' && pat[pi] != text[ti] {
                return false;
            }
            pi += 1;
            ti += 1;
        }
        ti == text.len()
    }
    rec(pattern.as_bytes(), id.as_bytes())
}

/// Byte span of the `[models].allowed_models` array, including brackets.
fn allowed_models_array_span(text: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut in_models = false;
    let mut i = 0;
    while i < text.len() {
        let line_end = text[i..].find('\n').map(|n| i + n).unwrap_or(text.len());
        let line = &text[i..line_end];
        let trimmed = line.trim();
        if crate::agent_home_config::parse_table_header(trimmed).is_some() {
            in_models = is_models_table_header(trimmed);
        } else if in_models && assignment_key_exact(trimmed) == Some("allowed_models") {
            let eq = line.find('=')?;
            let mut j = i + eq + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) != Some(&b'[') {
                return None;
            }
            let end = scan_toml_array_end(bytes, j)?;
            return Some((j, end));
        }
        i = if line_end < text.len() {
            line_end + 1
        } else {
            text.len()
        };
    }
    None
}

fn scan_toml_array_end(bytes: &[u8], open: usize) -> Option<usize> {
    if bytes.get(open) != Some(&b'[') {
        return None;
    }
    let mut i = open + 1;
    let mut depth = 1i32;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => i = skip_basic_string(bytes, i)?,
            b'\'' => i = skip_literal_string(bytes, i)?,
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn skip_basic_string(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    if bytes.get(start + 1) == Some(&b'"') && bytes.get(start + 2) == Some(&b'"') {
        return None;
    }
    let mut j = start + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => {
                if j + 1 >= bytes.len() {
                    return None;
                }
                j += 2;
            }
            b'"' => return Some(j + 1),
            b'\n' => return None,
            _ => j += 1,
        }
    }
    None
}

fn skip_literal_string(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'\'') {
        return None;
    }
    if bytes.get(start + 1) == Some(&b'\'') && bytes.get(start + 2) == Some(&b'\'') {
        return None;
    }
    let mut j = start + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\'' => return Some(j + 1),
            b'\n' => return None,
            _ => j += 1,
        }
    }
    None
}

fn parse_toml_string_array(array: &str) -> Option<Vec<String>> {
    let bytes = array.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1;
    let mut out = Vec::new();
    let mut expect_value = true;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b',' => {
                if expect_value {
                    return None;
                }
                expect_value = true;
                i += 1;
            }
            b']' => {
                let rest_ok = array[i + 1..].chars().all(char::is_whitespace);
                if rest_ok {
                    return Some(out);
                }
                return None;
            }
            b'"' => {
                if !expect_value {
                    return None;
                }
                let end = skip_basic_string(bytes, i)?;
                let raw = &array[i..end];
                out.push(unquote(raw));
                i = end;
                expect_value = false;
            }
            b'\'' => {
                if !expect_value {
                    return None;
                }
                let end = skip_literal_string(bytes, i)?;
                out.push(unquote(&array[i..end]));
                i = end;
                expect_value = false;
            }
            _ => return None,
        }
    }
    None
}

/// `grok` is the official `[models].default` token. A custom `[model.grok]`
/// section must not steal Official Use (#1214).
pub fn is_reserved_custom_provider_id(id: &str) -> bool {
    let t = id.trim().to_ascii_lowercase();
    t == OFFICIAL_DEFAULT_MODEL || t == "official"
}

fn route_from_default(def: Option<&str>, providers: &[CustomProvider]) -> (String, Option<String>) {
    if let Some(d) = def {
        let d = d.trim();
        if !d.is_empty()
            && !is_reserved_custom_provider_id(d)
            && providers.iter().any(|p| p.id == d)
        {
            return ("custom".into(), Some(d.to_string()));
        }
    }
    ("official".into(), None)
}

fn build_list_result(home: PathBuf, path: PathBuf, text: &str) -> ProvidersListResult {
    let def = get_models_default(text);
    let mut providers = Vec::new();
    for s in parse_model_sections(text) {
        if !is_custom(&s.fields) {
            continue;
        }
        // Per-model sections are CLI targets, not provider cards (#1394).
        if s.fields
            .get(APP_PARENT_PROVIDER_KEY)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
        {
            continue;
        }
        let model = s
            .fields
            .get("model")
            .cloned()
            .unwrap_or_else(|| s.id.clone());
        // UI shows the real upstream; CLI may use loopback sanitize proxy.
        let base_url = crate::relay_stream_proxy::effective_upstream_base(&s.fields);
        let name = s
            .fields
            .get("name")
            .cloned()
            .unwrap_or_else(|| s.id.clone());
        let has_api_key = s
            .fields
            .get("api_key")
            .map(|k| !k.trim().is_empty())
            .unwrap_or(false);
        let api_backend = normalize_backend(s.fields.get("api_backend").map(|s| s.as_str()));
        let provider_mode =
            normalize_provider_mode(s.fields.get(APP_PROVIDER_MODE_KEY).map(|s| s.as_str()));
        let is_default = def.as_deref() == Some(s.id.as_str());
        // Prefer model display names from catalog; fall back to request id (not
        // channel name) so multi-model rows stay distinct from the provider card.
        let models = decode_app_models(
            s.fields.get(APP_MODELS_KEY).map(|x| x.as_str()),
            &model,
            &model,
        );
        let efforts = decode_app_efforts(s.fields.get(APP_EFFORTS_KEY).map(|x| x.as_str()));
        let context_window = s
            .fields
            .get("context_window")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|n| *n > 0);
        let base_url_full_path = base_url_full_path_from_fields(&s.fields);
        let append_prompt =
            crate::store::sanitize_extra_rules(s.fields.get(APP_APPEND_PROMPT_KEY).cloned());
        let supports_vision = supports_vision_from_fields(&s.fields);
        let extra_headers =
            decode_extra_headers(s.fields.get(EXTRA_HEADERS_KEY).map(|s| s.as_str()));
        providers.push(CustomProvider {
            id: s.id,
            model,
            base_url,
            name,
            has_api_key,
            api_backend,
            provider_mode,
            is_default,
            models,
            efforts,
            context_window,
            base_url_full_path,
            append_prompt,
            supports_vision,
            extra_headers,
        });
    }
    let (active_source, active_provider_id) = route_from_default(def.as_deref(), &providers);
    ProvidersListResult {
        providers,
        default_model: def,
        active_source,
        active_provider_id,
        config_path: path.display().to_string(),
        agent_home: home.display().to_string(),
        switched_to_independent: false,
    }
}

/// Custom providers are written only under App agent-home. Shared mode uses
/// `GROK_HOME=~/.grok`, so those sections are invisible to the agent. When the
/// active route is (or becomes) custom, force independent mode (#557).
///
/// Returns `true` when the mode was changed on this call.
pub fn ensure_independent_for_custom_route() -> bool {
    match active_route() {
        ActiveRoute::Custom { .. } => {}
        ActiveRoute::Official => return false,
    }
    // Fast path on every subsequent spawn. Recheck inside the transaction
    // after releasing the provider config lock, never save a stale snapshot.
    if crate::store::load_settings().session_data_mode == "independent" {
        return false;
    }
    match crate::store::enter_independent_profile() {
        Ok(true) => {}
        Ok(false) => return false,
        Err(e) => {
            tracing::warn!(
                target: "providers",
                "failed to switch session_data_mode to independent for custom route: {e}"
            );
            return false;
        }
    }
    tracing::info!(
        target: "providers",
        "switched session_data_mode shared→independent so custom provider config.toml is live (#557)"
    );
    true
}

/// Publish a provider change and its derived per-model sections together.
/// Startup listing runs the same migrations without a user edit.
fn edit_providers<T>(
    edit: impl FnOnce(&mut String) -> Result<T, String>,
) -> Result<(String, T), String> {
    ensure_agent_home()?;
    edit_config(|text| {
        let result = edit(text)?;
        *text = repair_quoted_integer_fields(text);
        repair_reasoning_effort_support_fields(text);
        let next = sync_generic_model_sections_in_text(text);
        if next != *text {
            *text = next;
            include_custom_ids(text);
        }
        Ok(result)
    })
}

/// Snapshot-only parsing for callers that already hold the config lock.
pub(crate) fn provider_list_from_config(text: &str) -> ProvidersListResult {
    build_list_result(agent_home_dir(), agent_config_toml(), text)
}

/// Return the same bytes that were committed, or the original hand-written
/// sections of a read-only profile. Callers must not hold the config lock.
pub(crate) fn provider_snapshot() -> Result<String, String> {
    if agent_config_toml()
        .metadata()
        .is_ok_and(|m| m.permissions().readonly())
    {
        return read_config();
    }
    edit_providers(|_| Ok(())).map(|(text, ())| text)
}

pub fn list_custom_providers() -> Result<ProvidersListResult, String> {
    provider_snapshot().map(|text| provider_list_from_config(&text))
}

/// Current channel from `[models].default` vs custom provider sections.
pub fn active_route() -> ActiveRoute {
    match list_custom_providers() {
        Ok(list) if list.active_source == "custom" => {
            if let Some(id) = list.active_provider_id.filter(|s| !s.trim().is_empty()) {
                return ActiveRoute::Custom { id };
            }
            ActiveRoute::Official
        }
        _ => ActiveRoute::Official,
    }
}

/// Whether `id` is a configured custom provider route (not an official catalog model).
pub fn is_custom_provider_id(id: &str) -> bool {
    let id = id.trim();
    if id.is_empty() {
        return false;
    }
    list_custom_providers()
        .map(|list| list.providers.iter().any(|p| p.id == id))
        .unwrap_or(false)
}

pub fn provider_mode_for_id(id: &str) -> String {
    let id = id.trim();
    if id.is_empty() {
        return default_provider_mode();
    }
    list_custom_providers()
        .ok()
        .and_then(|list| list.providers.into_iter().find(|p| p.id == id))
        .map(|p| p.provider_mode)
        .unwrap_or_else(default_provider_mode)
}

/// Preserve the complete-path contract when callers edit only the active model
/// or context window and omit the provider form's URL toggle.
pub fn provider_base_url_full_path_for_id(id: &str) -> bool {
    let id = id.trim();
    if id.is_empty() {
        return false;
    }
    list_custom_providers()
        .ok()
        .and_then(|list| list.providers.into_iter().find(|p| p.id == id))
        .map(|p| p.base_url_full_path)
        .unwrap_or(false)
}

/// Extra system-prompt rules configured on this session’s custom channel.
///
/// Relays vary in what they need spelled out (tool syntax, language, refusal
/// style), so this rides `--rules` — appended to the agent's prompt rather than
/// replacing it. `None` on the official route or when the channel sets nothing.
pub fn provider_append_prompt(id: &str) -> Option<String> {
    if is_session_provider_official(id) {
        return None;
    }
    list_custom_providers()
        .ok()?
        .providers
        .into_iter()
        .find(|p| p.id == id)
        .and_then(|p| p.append_prompt)
}

/// Owning `[model.<id>]` section for a composer / `app_models[].id` catalog id.
///
/// Used when the App picker stores the request-body id (e.g. `qwen3.8-27b`)
/// while Grok Build `--model` only understands the TOML table name
/// (`qwen38-local`). Official catalog ids are never remapped, even when a
/// relay also lists `grok-4.7` in `app_models`. Section ids themselves are
/// excluded — callers use `is_custom_provider_id` for those.
pub fn custom_provider_id_for_catalog_model(catalog_id: &str) -> Option<String> {
    let catalog_id = catalog_id.trim();
    if catalog_id.is_empty() || is_official_catalog_model(catalog_id) {
        return None;
    }
    let list = list_custom_providers().ok()?;
    for p in &list.providers {
        if p.id == catalog_id {
            continue;
        }
        if p.model == catalog_id || p.models.iter().any(|m| m.id == catalog_id) {
            return Some(p.id.clone());
        }
    }
    None
}

/// Provider that uniquely lists `model`, for scheduling legacy rows.
///
/// Unlike [`custom_provider_id_for_catalog_model`], ambiguous matches return
/// `None`: a guessed route would silently send the model to the wrong relay.
pub fn custom_provider_id_for_model_unique(model: &str) -> Option<String> {
    let model = model.trim();
    if model.is_empty() || is_official_catalog_model(model) {
        return None;
    }
    let list = list_custom_providers().ok()?;
    let mut hits = list
        .providers
        .iter()
        .filter(|p| p.id != model && (p.model == model || p.models.iter().any(|m| m.id == model)));
    let first = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    Some(first.id.clone())
}

/// Model flag for `grok agent --model` and ACP `session/set_model`.
///
/// Grok Build behavior:
/// - Generic custom route: pass the **provider section id** (e.g. `yunyi`) and
///   do not keep OIDC `auth.json` in GROK_HOME.
/// - Explicit Grok Build proxy route: `AcpClient::spawn` replaces this alias
///   with the selected real catalog model after binding the native endpoint.
/// - Official route: pass a catalog id (`grok-4.7`); needs `auth.json`.
/// - Official route + stale custom `app_models[].id` (#1000): map back to the
///   owning section id so spawn `--model` and later `session/set_model` agree.
///   CLI `--model` does not resolve App-only `app_models` ids; ACP set_model can,
///   which previously caused turn-1 official / turn-2 custom silent switches.
///
/// `session/set_model` on a generic custom route sends that same section id.
/// The CLI picker name is the TOML header (`[model.api-top]`), and the `model`
/// field is only the id sent upstream. Passing the upstream id looks up a
/// missing section, falls through to the built-in Grok catalog, and 401s
/// because the custom home has no OIDC (#1294). A Grok Build-compatible relay
/// is the exception: spawn already binds the real catalog id, and set_model
/// repeats that id.
pub const SESSION_PROVIDER_OFFICIAL: &str = "official";

pub fn is_session_provider_official(id: &str) -> bool {
    let id = id.trim();
    id.is_empty() || id.eq_ignore_ascii_case(SESSION_PROVIDER_OFFICIAL)
}

/// Provider this chat should connect with. Missing → the global route.
pub fn session_route_provider_id(stored: Option<&str>) -> String {
    match stored.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) if is_session_provider_official(id) => SESSION_PROVIDER_OFFICIAL.into(),
        Some(id) => id.to_string(),
        None => match active_route() {
            ActiveRoute::Custom { id } => id,
            ActiveRoute::Official => SESSION_PROVIDER_OFFICIAL.into(),
        },
    }
}

/// How a composer provider pick relates to the route this chat already uses.
///
/// An empty stored id means "follow the global route". Writing that same
/// route onto the row is not a switch: respawning would drop the CLI resume
/// id and skip `session/set_model`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionProviderPick {
    SameRoute,
    RouteChanged,
}

/// Route a connect or a composer pick actually runs on.
///
/// SSH is always official (`connect_route_id(true, _)`), including when the
/// row or the pick names a custom provider.
pub fn connect_route_id(ssh: bool, stored_provider: Option<&str>) -> String {
    if ssh {
        SESSION_PROVIDER_OFFICIAL.to_string()
    } else {
        session_route_provider_id(stored_provider)
    }
}

pub fn session_provider_pick(
    ssh: bool,
    stored: Option<&str>,
    picked: Option<&str>,
) -> SessionProviderPick {
    let Some(picked) = picked.map(str::trim).filter(|s| !s.is_empty()) else {
        return SessionProviderPick::SameRoute;
    };
    let before = connect_route_id(ssh, stored);
    let after = connect_route_id(ssh, Some(picked));
    if before == after {
        SessionProviderPick::SameRoute
    } else {
        SessionProviderPick::RouteChanged
    }
}

/// Provider id to write for this pick. SSH never stores a custom id.
pub fn provider_id_to_persist(ssh: bool, picked: Option<&str>) -> Option<String> {
    let picked = picked.map(str::trim).filter(|s| !s.is_empty())?;
    if ssh && !is_session_provider_official(picked) {
        None
    } else {
        Some(picked.to_string())
    }
}

/// Model id to send with `session/set_model` after a provider pick.
///
/// A route change cold-spawns instead. SSH never sends a custom provider id.
pub fn set_model_id_after_provider_pick(
    ssh: bool,
    model_id: Option<&str>,
    picked_provider: Option<&str>,
) -> Option<String> {
    let model = model_id.map(str::trim).filter(|s| !s.is_empty())?;
    if ssh {
        let custom_provider = picked_provider
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|id| !is_session_provider_official(id));
        if custom_provider || is_custom_provider_id(model) {
            return None;
        }
    }
    Some(model.to_string())
}

/// What `composer_prefs_set` should do with one provider/model pick.
pub struct ComposerProviderPick {
    pub route_changed: bool,
    pub provider_to_persist: Option<String>,
    pub set_model_id: Option<String>,
}

pub fn composer_provider_pick(
    ssh: bool,
    stored: Option<&str>,
    picked_provider: Option<&str>,
    model_id: Option<&str>,
) -> ComposerProviderPick {
    let route_changed = matches!(
        session_provider_pick(ssh, stored, picked_provider),
        SessionProviderPick::RouteChanged
    );
    let provider_to_persist = provider_id_to_persist(ssh, picked_provider);
    let set_model_id = if route_changed {
        None
    } else {
        set_model_id_after_provider_pick(ssh, model_id, picked_provider)
    };
    ComposerProviderPick {
        route_changed,
        provider_to_persist,
        set_model_id,
    }
}

/// `--model` for a process bound to `provider_id`.
///
/// Official routes spawn with a catalog id. A generic custom route spawns with
/// the per-model section when one exists, otherwise the provider section.
/// A Grok Build-compatible relay still resolves to the catalog id.
pub fn spawn_model_for_provider(provider_id: &str, composer_model: &str) -> String {
    session_set_model_id_for(provider_id, composer_model)
}

/// `session/set_model` id for one chat on `provider_id`.
pub fn session_set_model_id_for(provider_id: &str, composer_model: &str) -> String {
    if is_session_provider_official(provider_id) {
        let m = composer_model.trim();
        if m.is_empty() || is_custom_provider_id(m) || m == OFFICIAL_DEFAULT_MODEL {
            return OFFICIAL_CATALOG_MODEL.into();
        }
        if is_official_catalog_model(m) {
            return m.into();
        }
        return m.into();
    }
    let id = provider_id.trim();
    // Resolve the channel and its per-model sections from the same version.
    let Ok(text) = provider_snapshot() else {
        return id.to_string();
    };
    let found = provider_list_from_config(&text)
        .providers
        .into_iter()
        .find(|p| p.id == id);
    let (models, allow_catalog_id) = match found {
        Some(p) => {
            let allow = p.provider_mode == PROVIDER_MODE_GROK_BUILD_PROXY;
            let mut ids = Vec::new();
            if !p.model.trim().is_empty() {
                ids.push(p.model);
            }
            ids.extend(p.models.into_iter().map(|entry| entry.id));
            (ids, allow)
        }
        None => (Vec::new(), false),
    };
    let sections = if allow_catalog_id {
        Vec::new()
    } else {
        generic_sections_for_provider(&text, id)
    };
    resolve_session_set_model_id(
        Some(id),
        composer_model,
        &models,
        allow_catalog_id,
        &sections,
    )
}

/// Pure half of [`session_set_model_id_for`]. `None` route means official; the
/// caller passes an already resolved official id.
///
/// `allow_catalog_id` is only for a Grok Build-compatible relay, whose spawn
/// already selected a real catalog id.
///
/// A generic relay's request body comes from `[model.<section>].model`.
/// CLI 1.0.70 accepts `session/set_model` of that section name (`matched by
/// map key`) and rejects an id that is neither a section nor some section's
/// `model` field (`unknown model id`). `generic_sections` lists the per-model
/// sections for this channel. When it is empty (old single-section config),
/// the provider id is still the right send — that section's `model` field is
/// what the CLI will put in the body (#1337, #1394).
pub fn resolve_session_set_model_id(
    custom_provider_id: Option<&str>,
    composer_model: &str,
    same_provider_models: &[String],
    allow_catalog_id: bool,
    generic_sections: &[GenericSectionBinding],
) -> String {
    let m = composer_model.trim();
    let Some(id) = custom_provider_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return if m.is_empty() {
            OFFICIAL_CATALOG_MODEL.into()
        } else {
            m.to_string()
        };
    };
    if allow_catalog_id
        && !m.is_empty()
        && m != id
        && same_provider_models.iter().any(|got| got == m)
    {
        return m.to_string();
    }
    if !allow_catalog_id && !m.is_empty() {
        if let Some(hit) = generic_sections.iter().find(|s| s.section_id == m) {
            return hit.section_id.clone();
        }
        if let Some(hit) = generic_sections.iter().find(|s| s.model_id == m) {
            return hit.section_id.clone();
        }
    }
    id.to_string()
}

pub fn agent_spawn_model_id(composer_model: &str) -> String {
    match active_route() {
        ActiveRoute::Custom { id } => spawn_model_for_provider(&id, composer_model),
        ActiveRoute::Official => {
            let m = composer_model.trim();
            if m.is_empty() || is_custom_provider_id(m) || m == OFFICIAL_DEFAULT_MODEL {
                return OFFICIAL_CATALOG_MODEL.into();
            }
            if is_official_catalog_model(m) {
                return m.into();
            }
            // Picker stored app_models[].id / active `model =` while route is still
            // official (common under session-scoped prefs + sticky settings.json).
            if let Some(provider_id) = custom_provider_id_for_catalog_model(m) {
                return spawn_model_for_provider(&provider_id, m);
            }
            m.into()
        }
    }
}

fn grok_build_proxy_spawn_from_section(
    section: &ModelSection,
    composer_model: &str,
) -> Option<GrokBuildProxySpawn> {
    if normalize_provider_mode(
        section
            .fields
            .get(APP_PROVIDER_MODE_KEY)
            .map(|s| s.as_str()),
    ) != PROVIDER_MODE_GROK_BUILD_PROXY
    {
        return None;
    }
    let base_url = crate::relay_stream_proxy::effective_upstream_base(&section.fields)
        .trim()
        .trim_end_matches('/')
        .to_string();
    let api_key = section.fields.get("api_key")?.trim().to_string();
    if base_url.is_empty() || api_key.is_empty() {
        return None;
    }
    let configured_model = section
        .fields
        .get("model")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(section.id.as_str());
    let models = decode_app_models(
        section.fields.get(APP_MODELS_KEY).map(|s| s.as_str()),
        configured_model,
        configured_model,
    );
    let requested = composer_model.trim();
    let model = if !requested.is_empty() && models.iter().any(|m| m.id == requested) {
        requested.to_string()
    } else {
        resolve_active_model(&models, configured_model)
    };
    let models_url = models_list_endpoint(&base_url).ok()?;
    Some(GrokBuildProxySpawn {
        base_url,
        models_url,
        api_key,
        model,
    })
}

fn grok_build_proxy_spawn_from_text(
    text: &str,
    composer_model: &str,
) -> Option<GrokBuildProxySpawn> {
    let default = get_models_default(text)?;
    let section = parse_model_sections(text)
        .into_iter()
        .find(|s| s.id == default)?;
    grok_build_proxy_spawn_from_section(&section, composer_model)
}

/// Proxy spawn for one chat's provider. Official, and any non-proxy section,
/// return `None` so a global proxy default cannot leak onto another chat.
fn grok_build_proxy_spawn_for_provider_text(
    text: &str,
    provider_id: &str,
    composer_model: &str,
) -> Option<GrokBuildProxySpawn> {
    if is_session_provider_official(provider_id) {
        return None;
    }
    let section = parse_model_sections(text)
        .into_iter()
        .find(|s| s.id == provider_id.trim())?;
    grok_build_proxy_spawn_from_section(&section, composer_model)
}

/// Resolve the active explicit Grok Build-compatible relay for one ACP spawn.
/// The key is returned only to the spawn caller and must never be logged.
pub fn active_grok_build_proxy_spawn(composer_model: &str) -> Option<GrokBuildProxySpawn> {
    let text = read_config().ok()?;
    grok_build_proxy_spawn_from_text(&text, composer_model)
}

/// Proxy env for a chat bound to `provider_id`, ignoring `[models].default`.
pub fn session_grok_build_proxy_spawn(
    provider_id: &str,
    composer_model: &str,
) -> Option<GrokBuildProxySpawn> {
    let text = read_config().ok()?;
    grok_build_proxy_spawn_for_provider_text(&text, provider_id, composer_model)
}

/// After official login / account switch: only the official route should
/// receive a copy of `~/.grok/auth.json` in agent-home. Custom relays must
/// keep that file out so Grok Build uses `[model.<id>].api_key`.
pub fn should_sync_cli_auth_after_account_change(route: &ActiveRoute) -> bool {
    matches!(route, ActiveRoute::Official)
}

/// Prepare agent-home auth material for the active route.
///
/// Custom: strip agent-home `auth.json` so inference uses `api_key` only.
/// Official: mirror `~/.grok/auth.json` into agent-home for OAuth.
pub fn route_auth_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    &LOCK
}

pub fn prepare_route_auth_for_agent() {
    let custom = matches!(active_route(), ActiveRoute::Custom { .. });
    prepare_route_auth(custom);
}

/// Prepare agent-home auth for one spawn. `custom` strips `auth.json` so the
/// process uses that provider's `api_key`. Official copies OIDC in.
/// Callers that spawn different providers must not overlap this write.
pub fn prepare_route_auth(custom: bool) {
    if custom {
        let _ = ensure_independent_for_custom_route();
        crate::account::clear_agent_home_auth();
        tracing::info!(
            target: "providers",
            "custom route spawn: cleared agent-home auth.json (api_key only)"
        );
    } else {
        debug_assert!(should_sync_cli_auth_after_account_change(
            &ActiveRoute::Official
        ));
        if let Err(e) = crate::account::sync_cli_auth_to_agent_home() {
            tracing::warn!(
                target: "providers",
                "official route: auth sync failed: {e}"
            );
        }
    }
    // Never import Claude/Cursor MCP catalogs into App agent-home sessions.
    let mode = crate::store::load_settings().session_data_mode;
    if let Err(e) = crate::agent_home_config::apply_compat_mcp_disabled(&mode) {
        tracing::warn!(
            target: "providers",
            "compat.claude/cursor mcps=false pin failed: {e}"
        );
    }
}

/// Switch active route: `official` or `custom` (+ provider_id).
///
/// Completely rebinds agent-home credentials so the next ACP spawn cannot
/// mix OIDC with a custom relay (or leave a relay as default when going official).
pub fn activate_provider(
    source: &str,
    provider_id: Option<&str>,
) -> Result<ProvidersListResult, String> {
    let source = source.trim().to_ascii_lowercase();
    match source.as_str() {
        "official" => {
            let result = set_default_model_id(OFFICIAL_DEFAULT_MODEL)?;
            // Restore official OAuth into agent-home; drop relay display fields.
            if let Err(e) = crate::account::sync_cli_auth_to_agent_home() {
                tracing::warn!(target: "providers", "activate official: auth sync: {e}");
            }
            let mut secrets = crate::store::load_secrets();
            secrets.relay_base_url = None;
            // Prefer catalog id for composer, not the synthetic "grok" default key.
            secrets.default_model = Some(OFFICIAL_CATALOG_MODEL.into());
            let _ = crate::store::save_secrets(&secrets);
            Ok(result)
        }
        "custom" => {
            let id = provider_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "providerId is required for custom source".to_string())?;
            let mut result = set_default_checked(id, true)?;
            // Critical: remove OIDC so Grok Build uses [model.<id>].api_key.
            crate::account::clear_agent_home_auth();
            if let Some(p) = result.providers.iter().find(|p| p.id == id) {
                let mut secrets = crate::store::load_secrets();
                secrets.relay_base_url = Some(p.base_url.clone());
                // Route id selects the channel; upstream model lives in config.toml.
                secrets.default_model = Some(id.to_string());
                let _ = crate::store::save_secrets(&secrets);
            }
            // #557: agent-home config is only live when GROK_HOME is agent-home.
            // set_default_model_id may already have switched; OR so we don't clobber.
            result.switched_to_independent =
                result.switched_to_independent || ensure_independent_for_custom_route();
            Ok(result)
        }
        _ => Err(format!("unknown source `{source}` (use official|custom)")),
    }
}

/// Whether a provider mutation should recycle warm ACP processes so the next
/// send reloads `config.toml` / auth material without a full app restart.
///
/// - `set_as_default` → active route or default model changed
/// - Mutated id is the active custom route → key / base_url / backend edit
pub fn provider_mutation_needs_agent_reload(
    set_as_default: bool,
    mutated_id: &str,
    result: &ProvidersListResult,
) -> bool {
    if set_as_default {
        return true;
    }
    let id = mutated_id.trim();
    if id.is_empty() {
        return false;
    }
    result.active_source == "custom" && result.active_provider_id.as_deref() == Some(id)
}

/// Starting the local listener can wait on Tokio. Resolve its port before the
/// transaction. The edit still rechecks the actual channel on its fresh text.
fn prepare_sanitize_port(
    input: &UpsertProviderInput,
    legacy_import: bool,
) -> Result<Option<u16>, String> {
    use crate::relay_stream_proxy::{
        ensure_started_blocking, host_needs_stream_sanitize, is_local_sanitize_proxy_url,
    };

    let base = input.base_url.trim();
    if !host_needs_stream_sanitize(base)
        || is_local_sanitize_proxy_url(base)
        || !(base.starts_with("http://") || base.starts_with("https://"))
    {
        return Ok(None);
    }
    let id = sanitize_id(&input.id)?;
    let current = provider_list_from_config(&read_config()?);
    let existing = current.providers.iter().find(|p| p.id == id);
    if (legacy_import && !current.providers.is_empty())
        || (input.create_only.unwrap_or(false) && existing.is_some())
    {
        return Ok(None);
    }
    let mode = input
        .provider_mode
        .as_deref()
        .or_else(|| existing.map(|p| p.provider_mode.as_str()));
    if normalize_provider_mode(mode) == PROVIDER_MODE_GROK_BUILD_PROXY {
        return Ok(None);
    }
    ensure_started_blocking().map(Some)
}

pub fn upsert_custom_provider(input: UpsertProviderInput) -> Result<ProvidersListResult, String> {
    let activate = input.set_as_default.unwrap_or(false);
    let port = prepare_sanitize_port(&input, false)?;
    let (text, ()) = edit_providers(|text| upsert_in_text(text, input, port))?;
    let mut result = provider_list_from_config(&text);
    if activate {
        // Auth and settings can consult the route. Never hold the config lock here.
        crate::account::clear_agent_home_auth();
        result.switched_to_independent = ensure_independent_for_custom_route();
    }
    Ok(result)
}

fn upsert_in_text(
    text: &mut String,
    input: UpsertProviderInput,
    port: Option<u16>,
) -> Result<(), String> {
    let id = sanitize_id(&input.id)?;
    let model = {
        let m = input.model.trim();
        if m.is_empty() {
            id.clone()
        } else {
            m.to_string()
        }
    };
    let api_backend = normalize_backend(input.api_backend.as_deref());

    let sections = parse_model_sections(text);
    let existing = sections.iter().find(|s| s.id == id);
    let provider_mode = match input.provider_mode.as_deref() {
        Some(raw) => normalize_provider_mode(Some(raw)),
        None => normalize_provider_mode(
            existing
                .and_then(|s| s.fields.get(APP_PROVIDER_MODE_KEY))
                .map(|s| s.as_str()),
        ),
    };

    // Full-path mode: UI switch. Omitted on edit keeps previous; create defaults false.
    let full_path = match input.base_url_full_path {
        Some(v) => v,
        None => existing
            .map(|s| base_url_full_path_from_fields(&s.fields))
            .unwrap_or(false),
    };
    let user_base = normalize_openai_base_url(input.base_url.trim(), &api_backend, full_path);
    if user_base.is_empty() {
        return Err("base_url is required".into());
    }
    if !(user_base.starts_with("http://") || user_base.starts_with("https://")) {
        return Err("base_url must start with http:// or https://".into());
    }
    let create_only = input.create_only.unwrap_or(false);
    if create_only && existing.is_some() {
        return Err(format!("provider id `{id}` already exists"));
    }
    // OpenCode Zen Go etc.: CLI talks to loopback sanitize proxy; real host in
    // app_upstream_base_url (ignored by Grok Build).
    let (base_url, app_upstream) = if provider_mode == PROVIDER_MODE_GROK_BUILD_PROXY {
        // Native catalog/proxy mode talks straight to the configured endpoint;
        // the generic SSE sanitizer is a different provider contract.
        (user_base.clone(), None)
    } else {
        crate::relay_stream_proxy::rewrite_base_with_port(
            &id,
            &user_base,
            &api_backend,
            full_path,
            port,
        )?
    };
    if is_reserved_custom_provider_id(&id) && existing.is_none() {
        return Err(format!(
            "provider id `{id}` is reserved for Official Grok — pick another id"
        ));
    }
    let prev_key = existing
        .and_then(|s| s.fields.get("api_key"))
        .cloned()
        .unwrap_or_default();
    // On create, never inherit a ghost key from a stale section (should not
    // exist when create_only, but keep the path explicit for overwrite upserts).
    let next_key = match input.api_key.as_deref() {
        None | Some("") => {
            if create_only {
                String::new()
            } else {
                prev_key
            }
        }
        Some(k) => k.trim().to_string(),
    };
    if next_key.is_empty() {
        return Err("api_key is required for custom providers".into());
    }

    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id.as_str())
        .to_string();

    let prev_app_models = existing.and_then(|s| s.fields.get(APP_MODELS_KEY)).cloned();
    let models = if let Some(ref list) = input.models {
        let mut cleaned = normalize_provider_models(list);
        if cleaned.is_empty() {
            cleaned = decode_app_models(None, &model, &model);
        }
        cleaned
    } else {
        decode_app_models(prev_app_models.as_deref(), &model, &model)
    };
    let model = resolve_active_model(&models, &model);
    let app_models_json = encode_app_models(&models);
    let active_model = models.iter().find(|m| m.id == model);

    let prev_app_efforts = existing
        .and_then(|s| s.fields.get(APP_EFFORTS_KEY))
        .cloned();
    let efforts = if let Some(ref list) = input.efforts {
        normalize_provider_efforts(list)
    } else if let Some(m) = active_model.filter(|m| !m.efforts.is_empty()) {
        normalize_provider_efforts(&m.efforts)
    } else {
        decode_app_efforts(prev_app_efforts.as_deref())
    };
    let app_efforts_json = encode_app_efforts(&efforts);

    // Context window: `Some(0)` clears → None; `Some(n>0)` sets;
    // `None` prefers the active model's window, else keeps the existing
    // channel value on edit (create-only → None).
    let resolved_context_window: Option<u64> = match input.context_window {
        Some(0) => None,
        Some(n) => Some(n),
        None => active_model
            .and_then(|m| m.context_window)
            .filter(|n| *n > 0)
            .or_else(|| {
                existing
                    .and_then(|s| s.fields.get("context_window"))
                    .and_then(|v| v.parse::<u64>().ok())
                    .filter(|n| *n > 0)
            }),
    };

    // Appended system-prompt rules: `Some("")` clears; `None` keeps the value
    // already on disk so an edit that omits the field is not a silent wipe.
    // `Some` is explicit even when sanitize turns "" into None — the old key
    // must not be copied back from the previous section.
    let append_prompt_explicit = input.append_prompt.is_some();
    let resolved_append_prompt: Option<String> = match input.append_prompt {
        Some(ref raw) => crate::store::sanitize_extra_rules(Some(raw.clone())),
        None => crate::store::sanitize_extra_rules(
            existing
                .and_then(|s| s.fields.get(APP_APPEND_PROMPT_KEY))
                .cloned(),
        ),
    };

    let supports_vision = match input.supports_vision {
        Some(v) => v,
        None => active_model
            .and_then(|m| m.supports_vision)
            .unwrap_or_else(|| {
                existing
                    .map(|s| supports_vision_from_fields(&s.fields))
                    .unwrap_or(false)
            }),
    };

    let extra_headers = match input.extra_headers {
        Some(ref list) => normalize_extra_headers(list),
        None => decode_extra_headers(
            existing
                .and_then(|s| s.fields.get(EXTRA_HEADERS_KEY))
                .map(|s| s.as_str()),
        ),
    };

    *text = remove_section(text, &id);
    let mut fields: Vec<(String, String)> = vec![
        ("model".into(), model),
        ("base_url".into(), base_url.clone()),
        ("name".into(), name),
        ("api_key".into(), next_key),
        ("api_backend".into(), api_backend),
        (APP_PROVIDER_MODE_KEY.into(), provider_mode),
        (APP_MODELS_KEY.into(), app_models_json),
    ];
    if full_path {
        fields.push((APP_BASE_URL_FULL_PATH_KEY.into(), "true".into()));
    }
    if supports_vision {
        fields.push((APP_SUPPORTS_VISION_KEY.into(), "true".into()));
    }
    if !app_efforts_json.is_empty() && app_efforts_json != "[]" {
        fields.push((APP_EFFORTS_KEY.into(), app_efforts_json));
    }
    fields.push((
        SUPPORTS_REASONING_EFFORT_KEY.into(),
        (!efforts.is_empty()).to_string(),
    ));
    if let Some(ref p) = resolved_append_prompt {
        fields.push((APP_APPEND_PROMPT_KEY.into(), p.clone()));
    }
    if let Some(n) = resolved_context_window {
        fields.push(("context_window".into(), n.to_string()));
    }
    let extra_headers_toml = encode_extra_headers_toml(&extra_headers);
    if !extra_headers_toml.is_empty() {
        fields.push((EXTRA_HEADERS_KEY.into(), extra_headers_toml));
    }
    if let Some(up) = app_upstream {
        fields.push((
            crate::relay_stream_proxy::APP_UPSTREAM_BASE_URL_KEY.into(),
            up,
        ));
    } else if crate::relay_stream_proxy::is_local_sanitize_proxy_url(&base_url) {
        // User re-saved a local proxy URL without retyping upstream: keep previous.
        if let Some(prev) = existing
            .and_then(|s| {
                s.fields
                    .get(crate::relay_stream_proxy::APP_UPSTREAM_BASE_URL_KEY)
            })
            .cloned()
            .filter(|s| !s.trim().is_empty())
        {
            fields.push((
                crate::relay_stream_proxy::APP_UPSTREAM_BASE_URL_KEY.into(),
                prev,
            ));
        }
    }
    if let Some(ex) = existing {
        let mut known: std::collections::HashSet<String> =
            fields.iter().map(|(k, _)| k.clone()).collect();
        // Always treated as managed — empty list must not copy the old table back.
        known.insert(EXTRA_HEADERS_KEY.into());
        // Explicit clear (`Some("")` → None) must drop the previous prompt.
        // Omitted (`None`) stays out of `known` so the kept value is copied.
        if append_prompt_explicit {
            known.insert(APP_APPEND_PROMPT_KEY.into());
        }
        for (k, v) in &ex.fields {
            if !known.contains(k) {
                fields.push((k.clone(), v.clone()));
            }
        }
    }
    *text = append_section(text, &id, &fields);

    if input.set_as_default.unwrap_or(false) {
        *text = set_models_default(text, &id);
    }

    include_custom_ids(text);
    Ok(())
}

pub fn remove_custom_provider(id: &str) -> Result<ProvidersListResult, String> {
    let id = sanitize_id(id)?;
    let (text, fell_back_official) = edit_providers(|text| {
        if !parse_model_sections(text).iter().any(|s| s.id == id) {
            return Err(format!("provider `{id}` not found"));
        }
        let fallback = get_models_default(text).as_deref() == Some(id.as_str());
        *text = remove_section(text, &id);
        // Verify the section is actually gone before reporting success.
        if parse_model_sections(text).iter().any(|s| s.id == id) {
            return Err(format!("failed to remove provider `{id}` from config"));
        }
        if fallback {
            *text = set_models_default(text, OFFICIAL_DEFAULT_MODEL);
        }
        Ok(fallback)
    })?;
    let result = provider_list_from_config(&text);
    if fell_back_official {
        prepare_route_auth_for_agent();
    }
    Ok(result)
}

pub fn set_default_model_id(model_id: &str) -> Result<ProvidersListResult, String> {
    set_default_checked(model_id, false)
}

fn set_default_checked(
    model_id: &str,
    require_custom: bool,
) -> Result<ProvidersListResult, String> {
    let id = model_id.trim();
    if id.is_empty() {
        return Err("modelId is required".into());
    }
    let (text, ()) = edit_providers(|text| {
        if require_custom
            && !provider_list_from_config(text)
                .providers
                .iter()
                .any(|p| p.id == id)
        {
            return Err(format!("unknown provider `{id}`"));
        }
        *text = set_models_default(text, id);
        Ok(())
    })?;
    let mut result = provider_list_from_config(&text);
    // #557: custom default must run under agent-home GROK_HOME.
    if result.active_source == "custom" {
        result.switched_to_independent = ensure_independent_for_custom_route();
    }
    Ok(result)
}

fn resolve_stored_key(provider_id: Option<&str>) -> String {
    let Some(pid) = provider_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let Ok(sid) = sanitize_id(pid) else {
        return String::new();
    };
    let Ok(text) = read_config() else {
        return String::new();
    };
    parse_model_sections(&text)
        .into_iter()
        .find(|s| s.id == sid)
        .and_then(|s| s.fields.get("api_key").cloned())
        .unwrap_or_default()
}

fn resolve_stored_base(provider_id: Option<&str>) -> String {
    let Some(pid) = provider_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let Ok(sid) = sanitize_id(pid) else {
        return String::new();
    };
    let Ok(text) = read_config() else {
        return String::new();
    };
    parse_model_sections(&text)
        .into_iter()
        .find(|s| s.id == sid)
        .and_then(|s| s.fields.get("base_url").cloned())
        .unwrap_or_default()
}

pub fn models_list_endpoint(base_url: &str) -> Result<String, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("base_url is required".into());
    }
    if base.to_ascii_lowercase().ends_with("/models") {
        return Ok(base.to_string());
    }
    Ok(format!("{base}/models"))
}

pub async fn ping_provider(
    base_url: Option<String>,
    api_key: Option<String>,
    provider_id: Option<String>,
) -> Result<ProviderPingResult, String> {
    let mut base = base_url.unwrap_or_default().trim().to_string();
    if base.is_empty() {
        base = resolve_stored_base(provider_id.as_deref());
    }
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err("base_url must start with http:// or https://".into());
    }
    let mut key = api_key.unwrap_or_default().trim().to_string();
    if key.is_empty() {
        key = resolve_stored_key(provider_id.as_deref());
    }
    let endpoint = models_list_endpoint(&base)?;
    let client = crate::proxy::apply_to_reqwest(reqwest::Client::builder())
        .timeout(std::time::Duration::from_secs(12))
        .build()
        .map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let mut req = client.get(&endpoint).header("Accept", "application/json");
    if !key.is_empty() {
        req = req.header("Authorization", format!("Bearer {key}"));
    }
    match req.send().await {
        Ok(res) => {
            let status = res.status().as_u16();
            let _ = res.bytes().await;
            Ok(ProviderPingResult {
                ok: true,
                latency_ms: t0.elapsed().as_millis() as u64,
                endpoint,
                status: Some(status),
                error: None,
            })
        }
        Err(e) => Ok(ProviderPingResult {
            ok: false,
            latency_ms: t0.elapsed().as_millis() as u64,
            endpoint,
            status: None,
            error: Some(e.to_string()),
        }),
    }
}

pub async fn list_remote_models(
    base_url: String,
    api_key: Option<String>,
    provider_id: Option<String>,
) -> Result<RemoteModelsResult, String> {
    let base = base_url.trim().to_string();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err("base_url must start with http:// or https://".into());
    }
    let mut key = api_key.unwrap_or_default().trim().to_string();
    if key.is_empty() {
        key = resolve_stored_key(provider_id.as_deref());
    }
    if key.is_empty() {
        return Err("api_key is required to list models".into());
    }
    let endpoint = models_list_endpoint(&base)?;
    let client = crate::proxy::apply_to_reqwest(reqwest::Client::builder())
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let res = client
        .get(&endpoint)
        .header("Authorization", format!("Bearer {key}"))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = res.status();
    let text = res.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!(
            "models HTTP {}: {}",
            status.as_u16(),
            text.chars().take(240).collect::<String>()
        ));
    }
    parse_remote_models_response(endpoint, &text)
}

/// Blocking model-catalog probe for import paths that already run on a
/// dedicated blocking worker. The key is request-only and must never be logged.
pub fn list_remote_models_blocking(
    base_url: &str,
    api_key: &str,
) -> Result<RemoteModelsResult, String> {
    let base = base_url.trim();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err("base_url must start with http:// or https://".into());
    }
    let key = api_key.trim();
    if key.is_empty() {
        return Err("api_key is required to list models".into());
    }
    let endpoint = models_list_endpoint(base)?;
    let client = crate::proxy::apply_to_reqwest_blocking(
        reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(20)),
    )
    .build()
    .map_err(|e| e.to_string())?;
    let res = client
        .get(&endpoint)
        .header("Authorization", format!("Bearer {key}"))
        .header("Accept", "application/json")
        .send()
        .map_err(|e| format!("request failed: {e}"))?;
    let status = res.status();
    let text = res.text().map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!(
            "models HTTP {}: {}",
            status.as_u16(),
            text.chars().take(240).collect::<String>()
        ));
    }
    parse_remote_models_response(endpoint, &text)
}

fn parse_remote_models_response(
    endpoint: String,
    text: &str,
) -> Result<RemoteModelsResult, String> {
    let data: serde_json::Value =
        serde_json::from_str(text).map_err(|_| "models response is not JSON".to_string())?;
    let arr = if let Some(a) = data.as_array() {
        a.clone()
    } else if let Some(a) = data.get("data").and_then(|d| d.as_array()) {
        a.clone()
    } else {
        Vec::new()
    };
    let mut models = Vec::new();
    for item in arr {
        let id = item
            .get("id")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(id) = id else { continue };
        let (supports_vision, supports_video) = remote_modalities(&item);
        models.push(RemoteModel {
            id: id.to_string(),
            owned_by: item
                .get("owned_by")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
            supports_backend_search: item
                .get("supports_backend_search")
                .and_then(|x| x.as_bool()),
            context_window: remote_context_window(&item),
            supports_vision,
            supports_video,
        });
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(RemoteModelsResult { endpoint, models })
}

fn json_positive_u64(v: &serde_json::Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        let Some(raw) = v.get(*key) else { continue };
        let n = if let Some(n) = raw.as_u64() {
            n
        } else if let Some(f) = raw.as_f64() {
            if f.is_finite() && f > 0.0 {
                f as u64
            } else {
                continue;
            }
        } else if let Some(s) = raw.as_str() {
            match s.replace(['_', ','], "").parse::<u64>() {
                Ok(n) => n,
                Err(_) => continue,
            }
        } else {
            continue;
        };
        if n > 0 {
            return Some(n);
        }
    }
    None
}

fn remote_context_window(item: &serde_json::Value) -> Option<u64> {
    const KEYS: &[&str] = &[
        "context_window",
        "contextWindow",
        "context_length",
        "contextLength",
        "max_model_len",
        "max_context_length",
    ];
    if let Some(n) = json_positive_u64(item, KEYS) {
        return Some(n);
    }
    if let Some(arch) = item.get("architecture") {
        if let Some(n) = json_positive_u64(arch, KEYS) {
            return Some(n);
        }
    }
    if let Some(top) = item.get("top_provider") {
        if let Some(n) = json_positive_u64(top, KEYS) {
            return Some(n);
        }
    }
    None
}

fn collect_modality_tokens(item: &serde_json::Value) -> String {
    let mut bits = String::new();
    let push = |out: &mut String, s: &str| {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&s.to_ascii_lowercase());
    };
    if let Some(s) = item
        .get("architecture")
        .and_then(|a| a.get("modality"))
        .and_then(|x| x.as_str())
    {
        push(&mut bits, s);
    }
    if let Some(arr) = item
        .get("architecture")
        .and_then(|a| a.get("input_modalities"))
        .and_then(|x| x.as_array())
    {
        for v in arr {
            if let Some(s) = v.as_str() {
                push(&mut bits, s);
            }
        }
    }
    for key in [
        "supports_vision",
        "vision",
        "supports_image",
        "supports_video",
    ] {
        if item.get(key).and_then(|x| x.as_bool()) == Some(true) {
            push(&mut bits, key);
        }
    }
    bits
}

fn remote_modalities(item: &serde_json::Value) -> (Option<bool>, Option<bool>) {
    let tokens = collect_modality_tokens(item);
    if tokens.is_empty() {
        return (None, None);
    }
    let vision =
        if tokens.contains("image") || tokens.contains("vision") || tokens.contains("multimodal") {
            Some(true)
        } else if item.get("supports_vision").and_then(|x| x.as_bool()) == Some(false) {
            Some(false)
        } else {
            None
        };
    let video = if tokens.contains("video") {
        Some(true)
    } else {
        None
    };
    (vision, video)
}

// ── Per-model connection probe (mirrors ZCode "测试模型") ─────────────────────

fn classify_test_status(status: u16) -> &'static str {
    match status {
        401 | 403 => "auth",
        404 => "model_not_found",
        429 => "rate_limit",
        s if s >= 500 => "server",
        _ => "unknown",
    }
}

/// Pull a human-readable reason out of an error response body.
///
/// Mirrors ZCode's `readHttpErrorMessage`: tries JSON `error` / `error.message`
/// / `message` / `detail`, strips HTML tags, collapses whitespace, truncates to
/// 240 chars. Falls back to `None` when nothing usable is present.
fn extract_http_error_message(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        v.get("error")
            .and_then(|e| {
                e.as_str().map(str::to_string).or_else(|| {
                    e.get("message")
                        .and_then(|m| m.as_str())
                        .map(str::to_string)
                })
            })
            .or_else(|| {
                v.get("message")
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            })
            .or_else(|| v.get("detail").and_then(|d| d.as_str()).map(str::to_string))
    } else {
        None
    };
    let raw = candidate.unwrap_or_else(|| trimmed.to_string());
    // strip HTML tags
    let no_tags = raw
        .chars()
        .fold((String::new(), false), |(mut out, mut in_tag), c| {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => out.push(c),
                _ => {}
            }
            (out, in_tag)
        })
        .0;
    // collapse whitespace
    let collapsed: String = no_tags.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed.chars().take(240).collect())
    }
}

/// Test whether a specific model id is usable on a custom provider by sending
/// one tiny non-streaming inference request. Success = HTTP 2xx (mirrors ZCode).
///
/// Honors each channel's `api_backend` (`chat_completions` | `responses` |
/// `messages`) so a responses-only relay is not falsely flagged as failing.
/// Probes the **real upstream**, unwrapping the loopback SSE-sanitize proxy
/// the same way the balance probe does.
pub async fn test_model_connection(
    base_url: Option<String>,
    api_key: Option<String>,
    provider_id: Option<String>,
    model: String,
    api_backend: Option<String>,
    base_url_full_path: Option<bool>,
) -> Result<ProviderTestResult, String> {
    let model = model.trim().to_string();
    if model.is_empty() {
        return Err("model id is required to test connection".into());
    }

    // Resolve base URL; unwrap loopback SSE-sanitize proxy → real upstream.
    let mut base = base_url.unwrap_or_default().trim().to_string();
    let mut fields_opt: Option<std::collections::HashMap<String, String>> = None;
    if base.is_empty() {
        fields_opt = resolve_provider_fields(provider_id.as_deref());
        if let Some(ref fields) = fields_opt {
            base = crate::relay_stream_proxy::effective_upstream_base(fields);
        }
    } else if crate::relay_stream_proxy::is_local_sanitize_proxy_url(&base) {
        fields_opt = resolve_provider_fields(provider_id.as_deref());
        if let Some(ref fields) = fields_opt {
            let up = crate::relay_stream_proxy::effective_upstream_base(fields);
            if !up.is_empty() {
                base = up;
            }
        }
    }
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err("base_url must start with http:// or https://".into());
    }

    // Resolve api key (form value wins; else stored config).
    let mut key = api_key.unwrap_or_default().trim().to_string();
    if key.is_empty() {
        key = resolve_stored_key(provider_id.as_deref());
    }

    // Resolve backend + full_path (form value wins; else stored config).
    let caller_backend = api_backend
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut backend = normalize_backend(caller_backend);
    let mut full_path = base_url_full_path.unwrap_or(false);
    if let Some(ref fields) = fields_opt {
        if caller_backend.is_none() {
            if let Some(b) = fields.get("api_backend") {
                backend = normalize_backend(Some(b));
            }
        }
        if !full_path {
            full_path = base_url_full_path_from_fields(fields);
        }
    }

    let root = normalize_openai_base_url(&base, &backend, full_path);
    // Per-backend endpoint path + minimal body (matches ZCode connectivity probe).
    let (path, body) = match backend.as_str() {
        "responses" => (
            "/responses",
            serde_json::json!({ "model": model, "input": "hi", "max_output_tokens": 1 })
                .to_string(),
        ),
        "messages" => (
            // Anthropic-style: normalize_openai_base_url already ensured `/v1`.
            "/messages",
            serde_json::json!({
                "model": model,
                "max_tokens": 1,
                "messages": [{ "role": "user", "content": "hi" }]
            })
            .to_string(),
        ),
        _ => (
            // chat_completions (default)
            "/chat/completions",
            serde_json::json!({
                "model": model,
                "max_tokens": 1,
                "messages": [{ "role": "user", "content": "hi" }]
            })
            .to_string(),
        ),
    };
    let endpoint = format!("{root}{path}");

    let client = crate::proxy::apply_to_reqwest(reqwest::Client::builder())
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let mut req = client
        .post(&endpoint)
        .header("content-type", "application/json")
        .header("accept", "application/json");
    if !key.is_empty() {
        req = req.header("Authorization", format!("Bearer {key}"));
    }
    // Anthropic-style channels need the version header + x-api-key (ZCode sends both).
    if backend == "messages" {
        req = req
            .header("anthropic-version", "2023-06-01")
            .header("x-api-key", &key);
    }

    match req.body(body).send().await {
        Ok(res) => {
            let status_code = res.status().as_u16();
            let text = res.text().await.unwrap_or_default();
            let latency_ms = t0.elapsed().as_millis() as u64;
            if res_is_success(status_code) {
                return Ok(ProviderTestResult {
                    ok: true,
                    latency_ms,
                    endpoint,
                    status: Some(status_code),
                    error_kind: None,
                    error: None,
                });
            }
            let error_kind = classify_test_status(status_code).to_string();
            let error =
                extract_http_error_message(&text).unwrap_or_else(|| format!("HTTP {status_code}"));
            Ok(ProviderTestResult {
                ok: false,
                latency_ms,
                endpoint,
                status: Some(status_code),
                error_kind: Some(error_kind),
                error: Some(error),
            })
        }
        Err(e) => {
            let latency_ms = t0.elapsed().as_millis() as u64;
            let error_kind = if e.is_timeout() { "timeout" } else { "network" };
            Ok(ProviderTestResult {
                ok: false,
                latency_ms,
                endpoint,
                status: None,
                error_kind: Some(error_kind.into()),
                error: Some(e.to_string()),
            })
        }
    }
}

fn res_is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

// ── Provider balance probe (DeepSeek first; extensible adapters) ─────────────

/// One currency row from a balance/plan probe (amounts stay strings).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBalanceLine {
    pub currency: String,
    pub total_balance: String,
    pub granted_balance: String,
    pub topped_up_balance: String,
}

/// Normalized balance / plan probe result for the UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBalanceResult {
    /// `balance` | `plan` | `unsupported`
    pub kind: String,
    pub provider: String,
    pub endpoint: String,
    pub ok: bool,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `auth` | `network` | `timeout` | `unsupported` | `other`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balances: Option<Vec<ProviderBalanceLine>>,
}

const DEEPSEEK_BALANCE_HOST: &str = "api.deepseek.com";
const DEEPSEEK_BALANCE_FIXED: &str = "https://api.deepseek.com/user/balance";

/// Host component of a URL (lowercase), empty if unparseable.
pub fn url_host_lower(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    // Prefer full URL parse; fall back to stripping scheme manually.
    if let Ok(u) = url::Url::parse(t) {
        return u.host_str().unwrap_or("").to_ascii_lowercase();
    }
    let rest = t
        .strip_prefix("https://")
        .or_else(|| t.strip_prefix("http://"))
        .unwrap_or(t);
    rest.split('/')
        .next()
        .unwrap_or("")
        .split('@')
        .next_back()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Whether this channel can use DeepSeek's official balance API.
pub fn is_deepseek_balance_target(provider_id: Option<&str>, base_url: &str) -> bool {
    let host = url_host_lower(base_url);
    if host == DEEPSEEK_BALANCE_HOST || host.ends_with(&format!(".{DEEPSEEK_BALANCE_HOST}")) {
        return true;
    }
    let id = provider_id.unwrap_or("").trim().to_ascii_lowercase();
    if id.is_empty() {
        return false;
    }
    id == "deepseek" || id.starts_with("deepseek-") || id.ends_with("-deepseek")
}

/// Build DeepSeek balance URL from a stored OpenAI-compatible base.
///
/// Balance lives at origin root (`/user/balance`), **not** under `/v1`.
pub fn deepseek_balance_endpoint(base_url: &str) -> Result<String, String> {
    let t = base_url.trim();
    if t.is_empty() {
        return Ok(DEEPSEEK_BALANCE_FIXED.to_string());
    }
    let host = url_host_lower(t);
    if !host.is_empty()
        && host != DEEPSEEK_BALANCE_HOST
        && !host.ends_with(&format!(".{DEEPSEEK_BALANCE_HOST}"))
    {
        // Id-matched DeepSeek with a non-DeepSeek host → still hit official API.
        return Ok(DEEPSEEK_BALANCE_FIXED.to_string());
    }
    if let Ok(u) = url::Url::parse(t) {
        let mut origin = format!(
            "{}://{}",
            u.scheme(),
            u.host_str().unwrap_or(DEEPSEEK_BALANCE_HOST)
        );
        if let Some(port) = u.port() {
            origin.push(':');
            origin.push_str(&port.to_string());
        }
        return Ok(format!("{origin}/user/balance"));
    }
    // Manual strip: remove path after host, especially trailing /v1.
    let rest = t
        .strip_prefix("https://")
        .or_else(|| t.strip_prefix("http://"))
        .unwrap_or(t);
    let scheme = if t.starts_with("http://") {
        "http"
    } else {
        "https"
    };
    let host_part = rest.split('/').next().unwrap_or(DEEPSEEK_BALANCE_HOST);
    Ok(format!("{scheme}://{host_part}/user/balance"))
}

/// Parse DeepSeek `GET /user/balance` JSON. Amounts stay strings.
pub fn parse_deepseek_balance_json(body: &str) -> Result<(bool, Vec<ProviderBalanceLine>), String> {
    let data: serde_json::Value =
        serde_json::from_str(body).map_err(|_| "balance response is not JSON".to_string())?;
    let is_available = data
        .get("is_available")
        .and_then(|v| v.as_bool())
        .ok_or_else(|| "balance response missing is_available".to_string())?;
    let mut lines = Vec::new();
    if let Some(arr) = data.get("balance_infos").and_then(|v| v.as_array()) {
        for item in arr {
            let currency = item
                .get("currency")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("")
                .to_string();
            // Amounts may arrive as string or number — always store as string.
            let as_str = |key: &str| -> Option<String> {
                let v = item.get(key)?;
                if let Some(s) = v.as_str() {
                    let t = s.trim();
                    if t.is_empty() {
                        return None;
                    }
                    return Some(t.to_string());
                }
                if let Some(n) = v.as_f64() {
                    // Avoid inventing trailing zeros; keep compact display.
                    return Some(n.to_string());
                }
                if let Some(n) = v.as_i64() {
                    return Some(n.to_string());
                }
                None
            };
            let Some(total) = as_str("total_balance") else {
                continue;
            };
            lines.push(ProviderBalanceLine {
                currency,
                total_balance: total,
                granted_balance: as_str("granted_balance").unwrap_or_default(),
                topped_up_balance: as_str("topped_up_balance").unwrap_or_default(),
            });
        }
    }
    Ok((is_available, lines))
}

fn resolve_provider_fields(
    provider_id: Option<&str>,
) -> Option<std::collections::HashMap<String, String>> {
    let pid = provider_id.map(str::trim).filter(|s| !s.is_empty())?;
    let sid = sanitize_id(pid).ok()?;
    let text = read_config().ok()?;
    parse_model_sections(&text)
        .into_iter()
        .find(|s| s.id == sid)
        .map(|s| s.fields)
}

fn resolve_balance_base(base_url: Option<&str>, provider_id: Option<&str>) -> String {
    let mut base = base_url.unwrap_or("").trim().to_string();
    if base.is_empty() {
        if let Some(fields) = resolve_provider_fields(provider_id) {
            base = crate::relay_stream_proxy::effective_upstream_base(&fields);
        }
    } else if crate::relay_stream_proxy::is_local_sanitize_proxy_url(&base) {
        if let Some(fields) = resolve_provider_fields(provider_id) {
            let up = crate::relay_stream_proxy::effective_upstream_base(&fields);
            if !up.is_empty() {
                base = up;
            }
        }
    }
    base
}

/// Query provider balance (Phase 1: DeepSeek only).
pub async fn query_provider_balance(
    base_url: Option<String>,
    api_key: Option<String>,
    provider_id: Option<String>,
) -> Result<ProviderBalanceResult, String> {
    let base = resolve_balance_base(base_url.as_deref(), provider_id.as_deref());
    let pid = provider_id.as_deref();

    if !is_deepseek_balance_target(pid, &base) {
        return Ok(ProviderBalanceResult {
            kind: "unsupported".into(),
            provider: "unknown".into(),
            endpoint: String::new(),
            ok: false,
            latency_ms: 0,
            status: None,
            error: Some("Balance probe is only supported for DeepSeek (api.deepseek.com)".into()),
            error_kind: Some("unsupported".into()),
            is_available: None,
            balances: None,
        });
    }

    let mut key = api_key.unwrap_or_default().trim().to_string();
    if key.is_empty() {
        key = resolve_stored_key(pid);
    }
    if key.is_empty() {
        return Ok(ProviderBalanceResult {
            kind: "balance".into(),
            provider: "deepseek".into(),
            endpoint: deepseek_balance_endpoint(&base)
                .unwrap_or_else(|_| DEEPSEEK_BALANCE_FIXED.into()),
            ok: false,
            latency_ms: 0,
            status: None,
            error: Some("api_key is required to query balance".into()),
            error_kind: Some("auth".into()),
            is_available: None,
            balances: None,
        });
    }

    let endpoint = deepseek_balance_endpoint(&base)?;
    let client = crate::proxy::apply_to_reqwest(reqwest::Client::builder())
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let req = client
        .get(&endpoint)
        .header("Authorization", format!("Bearer {key}"))
        .header("Accept", "application/json");

    match req.send().await {
        Ok(res) => {
            let status = res.status();
            let code = status.as_u16();
            let text = res.text().await.unwrap_or_default();
            let latency_ms = t0.elapsed().as_millis() as u64;
            if code == 401 || code == 403 {
                return Ok(ProviderBalanceResult {
                    kind: "balance".into(),
                    provider: "deepseek".into(),
                    endpoint,
                    ok: false,
                    latency_ms,
                    status: Some(code),
                    error: Some(format!(
                        "balance HTTP {}: {}",
                        code,
                        text.chars().take(200).collect::<String>()
                    )),
                    error_kind: Some("auth".into()),
                    is_available: None,
                    balances: None,
                });
            }
            if !status.is_success() {
                return Ok(ProviderBalanceResult {
                    kind: "balance".into(),
                    provider: "deepseek".into(),
                    endpoint,
                    ok: false,
                    latency_ms,
                    status: Some(code),
                    error: Some(format!(
                        "balance HTTP {}: {}",
                        code,
                        text.chars().take(200).collect::<String>()
                    )),
                    error_kind: Some("other".into()),
                    is_available: None,
                    balances: None,
                });
            }
            match parse_deepseek_balance_json(&text) {
                Ok((is_available, balances)) => Ok(ProviderBalanceResult {
                    kind: "balance".into(),
                    provider: "deepseek".into(),
                    endpoint,
                    ok: true,
                    latency_ms,
                    status: Some(code),
                    error: None,
                    error_kind: None,
                    is_available: Some(is_available),
                    balances: Some(balances),
                }),
                Err(e) => Ok(ProviderBalanceResult {
                    kind: "balance".into(),
                    provider: "deepseek".into(),
                    endpoint,
                    ok: false,
                    latency_ms,
                    status: Some(code),
                    error: Some(e),
                    error_kind: Some("other".into()),
                    is_available: None,
                    balances: None,
                }),
            }
        }
        Err(e) => {
            let latency_ms = t0.elapsed().as_millis() as u64;
            let msg = e.to_string();
            let kind = if e.is_timeout() || msg.to_ascii_lowercase().contains("timed out") {
                "timeout"
            } else {
                "network"
            };
            Ok(ProviderBalanceResult {
                kind: "balance".into(),
                provider: "deepseek".into(),
                endpoint,
                ok: false,
                latency_ms,
                status: None,
                error: Some(msg),
                error_kind: Some(kind.into()),
                is_available: None,
                balances: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_and_endpoint() {
        assert_eq!(sanitize_id("My Relay").unwrap(), "my-relay");
        assert!(models_list_endpoint("https://x.example/v1")
            .unwrap()
            .ends_with("/v1/models"));
    }

    #[test]
    fn allowlist_absent_is_left_alone() {
        let text = "\
[models]
default = \"kiro\"

[model.kiro]
model = \"simple-task\"
base_url = \"http://127.0.0.1:8080/v1\"
";
        assert!(union_custom_ids_into_allowed_models(text, &["kiro".into()]).is_none());
    }

    #[test]
    fn allowlist_gains_uncovered_section_ids_and_keeps_patterns() {
        let text = "\
[models]
default = \"kiro\"
allowed_models = [\"claude-*\", \"gpt-*\", \"auto*\"]

[model.kiro]
model = \"simple-task\"
base_url = \"http://127.0.0.1:8080/v1\"
";
        let next = union_custom_ids_into_allowed_models(text, &["kiro".into(), "auto".into()])
            .expect("kiro is not covered");
        let allow_line = next
            .lines()
            .find(|line| line.contains("allowed_models"))
            .unwrap();
        assert!(allow_line.contains("\"claude-*\""));
        assert!(allow_line.contains("\"gpt-*\""));
        assert!(allow_line.contains("\"auto*\""));
        assert!(allow_line.contains("\"kiro\""));
        assert!(!allow_line.contains("simple-task"));
        assert!(
            union_custom_ids_into_allowed_models(&next, &["kiro".into(), "auto".into()]).is_none()
        );
    }

    #[test]
    fn allowlist_multiline_array_and_non_array_are_safe() {
        let text = "\
[models]
allowed_models = [
  \"claude-*\",
  # user note
]

[model.ada-openai]
base_url = \"http://example/v1\"
model = \"auto\"
";
        let ids = custom_section_ids(text);
        assert_eq!(ids, vec!["ada-openai".to_string()]);
        let next = union_custom_ids_into_allowed_models(text, &ids).expect("append");
        assert!(next.contains("ada-openai"));
        assert!(next.contains("claude-*"));
        assert!(union_custom_ids_into_allowed_models(
            "[models]\nallowed_models = \"kiro\"\n",
            &["kiro".into()],
        )
        .is_none());
    }

    #[test]
    fn allowlist_file_edit_stays_in_agent_home() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "grok-app-allowlist-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("agent-home")).unwrap();
        let previous = std::env::var_os("GROK_APP_HOME");
        std::env::set_var("GROK_APP_HOME", &tmp);
        let decoy = tmp.join("shared-grok-config.toml");
        std::fs::write(&decoy, "allowed_models = [\"claude-*\"]\n").unwrap();
        std::fs::write(
            crate::paths::agent_config_toml(),
            "\
[models]
allowed_models = [\"claude-*\"]

[model.kiro]
model = \"simple-task\"
base_url = \"http://127.0.0.1:8080/v1\"
",
        )
        .unwrap();
        ensure_custom_ids_in_allowed_models().unwrap();
        let home = std::fs::read_to_string(crate::paths::agent_config_toml()).unwrap();
        let allow_line = home
            .lines()
            .find(|line| line.contains("allowed_models"))
            .unwrap();
        assert!(allow_line.contains("\"kiro\""));
        assert!(allow_line.contains("\"claude-*\""));
        assert!(!allow_line.contains("simple-task"));
        assert_eq!(
            std::fs::read_to_string(&decoy).unwrap(),
            "allowed_models = [\"claude-*\"]\n"
        );
        ensure_custom_ids_in_allowed_models().unwrap();
        assert_eq!(
            std::fs::read_to_string(crate::paths::agent_config_toml()).unwrap(),
            home
        );
        match previous {
            Some(v) => std::env::set_var("GROK_APP_HOME", v),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn sample_provider(id: &str) -> CustomProvider {
        CustomProvider {
            id: id.into(),
            model: "m".into(),
            base_url: "https://ex/v1".into(),
            name: id.into(),
            has_api_key: true,
            api_backend: "responses".into(),
            provider_mode: PROVIDER_MODE_GENERIC.into(),
            is_default: false,
            models: vec![],
            efforts: vec![],
            context_window: None,
            base_url_full_path: false,
            append_prompt: None,
            supports_vision: false,
            extra_headers: vec![],
        }
    }

    #[test]
    fn official_default_is_not_a_custom_route_even_if_id_collides() {
        let grok = [sample_provider("grok")];
        let (source, pid) = route_from_default(Some("grok"), &grok);
        assert_eq!(source, "official");
        assert_eq!(pid, None);

        let relay = [sample_provider("relay")];
        let (custom_src, custom_id) = route_from_default(Some("relay"), &relay);
        assert_eq!(custom_src, "custom");
        assert_eq!(custom_id.as_deref(), Some("relay"));
    }

    #[test]
    fn reserved_custom_ids() {
        assert!(is_reserved_custom_provider_id("grok"));
        assert!(is_reserved_custom_provider_id("GROK"));
        assert!(is_reserved_custom_provider_id("official"));
        assert!(!is_reserved_custom_provider_id("grok-relay"));
        assert!(!is_reserved_custom_provider_id("relay"));
    }

    #[test]
    fn deepseek_balance_endpoint_strips_v1() {
        assert_eq!(
            deepseek_balance_endpoint("https://api.deepseek.com/v1").unwrap(),
            "https://api.deepseek.com/user/balance"
        );
        assert_eq!(
            deepseek_balance_endpoint("https://api.deepseek.com/v1/").unwrap(),
            "https://api.deepseek.com/user/balance"
        );
        assert_eq!(
            deepseek_balance_endpoint("https://api.deepseek.com").unwrap(),
            "https://api.deepseek.com/user/balance"
        );
        // Id-only path with non-DeepSeek host still uses official endpoint.
        assert_eq!(
            deepseek_balance_endpoint("https://relay.example.com/v1").unwrap(),
            "https://api.deepseek.com/user/balance"
        );
    }

    #[test]
    fn deepseek_balance_target_detect() {
        assert!(is_deepseek_balance_target(
            Some("deepseek"),
            "https://api.deepseek.com/v1"
        ));
        assert!(is_deepseek_balance_target(
            None,
            "https://api.deepseek.com/v1"
        ));
        assert!(is_deepseek_balance_target(Some("deepseek"), ""));
        assert!(!is_deepseek_balance_target(
            Some("amux"),
            "https://api.amux.ai/v1"
        ));
        assert!(!is_deepseek_balance_target(
            Some("opencode-go"),
            "https://opencode.ai/zen/go/v1"
        ));
        assert!(!is_deepseek_balance_target(
            Some("volcano-ark"),
            "https://ark.cn-beijing.volces.com/api/plan/v3"
        ));
    }

    #[test]
    fn parse_deepseek_balance_cny_fixture() {
        let body = r#"{
            "is_available": true,
            "balance_infos": [
                {
                    "currency": "CNY",
                    "total_balance": "110.00",
                    "granted_balance": "10.00",
                    "topped_up_balance": "100.00"
                }
            ]
        }"#;
        let (avail, lines) = parse_deepseek_balance_json(body).unwrap();
        assert!(avail);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].currency, "CNY");
        assert_eq!(lines[0].total_balance, "110.00");
        assert_eq!(lines[0].granted_balance, "10.00");
        assert_eq!(lines[0].topped_up_balance, "100.00");
    }

    #[test]
    fn parse_deepseek_balance_empty_infos() {
        let body = r#"{"is_available": false, "balance_infos": []}"#;
        let (avail, lines) = parse_deepseek_balance_json(body).unwrap();
        assert!(!avail);
        assert!(lines.is_empty());
    }

    #[test]
    fn normalizes_missing_v1() {
        assert_eq!(
            normalize_openai_base_url("https://api.yunyi.ai", "chat_completions", false),
            "https://api.yunyi.ai/v1"
        );
        assert_eq!(
            normalize_openai_base_url("https://api.yunyi.ai/v1", "chat_completions", false),
            "https://api.yunyi.ai/v1"
        );
        assert_eq!(
            normalize_openai_base_url("https://api.yunyi.ai/v1/", "chat_completions", false),
            "https://api.yunyi.ai/v1"
        );
    }

    #[test]
    fn full_path_skips_v1_append() {
        // Volcengine Ark Coding Plan roots must not gain trailing /v1.
        assert_eq!(
            normalize_openai_base_url(
                "https://ark.cn-beijing.volces.com/api/coding",
                "messages",
                true
            ),
            "https://ark.cn-beijing.volces.com/api/coding"
        );
        assert_eq!(
            normalize_openai_base_url(
                "https://ark.cn-beijing.volces.com/api/coding/v3/",
                "responses",
                true
            ),
            "https://ark.cn-beijing.volces.com/api/coding/v3"
        );
        // Legacy default still appends.
        assert_eq!(
            normalize_openai_base_url(
                "https://ark.cn-beijing.volces.com/api/coding",
                "messages",
                false
            ),
            "https://ark.cn-beijing.volces.com/api/coding/v1"
        );
    }

    #[test]
    fn parses_full_path_bool_fields() {
        assert!(!parse_app_bool_field(None));
        assert!(!parse_app_bool_field(Some("")));
        assert!(parse_app_bool_field(Some("true")));
        assert!(parse_app_bool_field(Some("1")));
        assert!(parse_app_bool_field(Some("YES")));
        assert!(!parse_app_bool_field(Some("false")));
        let mut m = std::collections::HashMap::new();
        m.insert(APP_BASE_URL_FULL_PATH_KEY.into(), "true".into());
        assert!(base_url_full_path_from_fields(&m));
    }

    #[test]
    fn provider_mode_is_explicit_and_defaults_generic() {
        assert_eq!(normalize_provider_mode(None), PROVIDER_MODE_GENERIC);
        assert_eq!(
            normalize_provider_mode(Some("grok_build_proxy")),
            PROVIDER_MODE_GROK_BUILD_PROXY
        );
        assert_eq!(
            normalize_provider_mode(Some("beefapi")),
            PROVIDER_MODE_GENERIC,
            "provider host or id must never opt into native semantics"
        );
    }

    #[test]
    fn native_proxy_requires_live_backend_search_capability() {
        let remote = vec![
            RemoteModel {
                id: "grok-4.6".into(),
                owned_by: None,
                supports_backend_search: Some(true),
                ..Default::default()
            },
            RemoteModel {
                id: "grok-4.5".into(),
                owned_by: None,
                supports_backend_search: None,
                ..Default::default()
            },
        ];
        let selected = vec![ProviderModelEntry::named("grok-4.6", "Grok 4.6")];
        assert!(validate_grok_build_proxy_models(&remote, &selected).is_ok());

        let unsupported = vec![ProviderModelEntry::named("grok-4.5", "Grok 4.5")];
        assert!(validate_grok_build_proxy_models(&remote, &unsupported)
            .unwrap_err()
            .contains("supports_backend_search=true"));
    }

    #[test]
    fn native_proxy_spawn_uses_real_model_and_process_only_binding() {
        let models = encode_app_models(&[
            ProviderModelEntry::named("grok-4.6", "Grok 4.6"),
            ProviderModelEntry::named("grok-4.5", "Grok 4.5"),
        ]);
        let text = set_models_default(
            &append_section(
                "",
                "beef-relay",
                &[
                    ("model".into(), "grok-4.6".into()),
                    ("base_url".into(), "https://relay.example/v1".into()),
                    ("api_key".into(), "runtime-key".into()),
                    ("api_backend".into(), "responses".into()),
                    (
                        APP_PROVIDER_MODE_KEY.into(),
                        PROVIDER_MODE_GROK_BUILD_PROXY.into(),
                    ),
                    (APP_MODELS_KEY.into(), models),
                ],
            ),
            "beef-relay",
        );
        let spawn = grok_build_proxy_spawn_from_text(&text, "grok-4.5").expect("spawn");
        assert_eq!(spawn.model, "grok-4.5");
        assert_ne!(spawn.model, "beef-relay");
        assert_eq!(spawn.base_url, "https://relay.example/v1");
        assert_eq!(spawn.models_url, "https://relay.example/v1/models");
        assert_eq!(spawn.api_key, "runtime-key");

        let generic = text.replace(
            "app_provider_mode = \"grok_build_proxy\"",
            "app_provider_mode = \"generic\"",
        );
        assert!(grok_build_proxy_spawn_from_text(&generic, "grok-4.5").is_none());

        // A chat bound to this section still resolves when it is not the global default.
        let other_default = set_models_default(&text, "grok-4.7");
        let spawned =
            grok_build_proxy_spawn_for_provider_text(&other_default, "beef-relay", "grok-4.5")
                .expect("section spawn");
        assert_eq!(spawned.model, "grok-4.5");
        assert!(grok_build_proxy_spawn_for_provider_text(&text, "official", "grok-4.5").is_none());
        assert!(grok_build_proxy_spawn_from_text(&other_default, "grok-4.5").is_none());
    }

    #[test]
    fn mutation_reload_when_default_or_active() {
        let active = ProvidersListResult {
            providers: vec![CustomProvider {
                id: "relay".into(),
                model: "m".into(),
                base_url: "https://ex/v1".into(),
                name: "Relay".into(),
                has_api_key: true,
                api_backend: "responses".into(),
                provider_mode: PROVIDER_MODE_GENERIC.into(),
                is_default: true,
                models: vec![ProviderModelEntry::named("m", "m")],
                efforts: vec![],
                context_window: None,
                base_url_full_path: false,
                append_prompt: None,
                supports_vision: false,
                extra_headers: vec![],
            }],
            default_model: Some("relay".into()),
            active_source: "custom".into(),
            active_provider_id: Some("relay".into()),
            config_path: String::new(),
            agent_home: String::new(),
            switched_to_independent: false,
        };
        // Generic relay with no per-model section yet: the API model id is not
        // a CLI section. Sending it falls through to the built-in catalog (#1294).
        assert_eq!(
            resolve_session_set_model_id(
                Some("api-top"),
                "grok-4.6",
                &["grok-4.6".into(), "grok-4.5".into()],
                false,
                &[],
            ),
            "api-top"
        );
        assert_eq!(
            resolve_session_set_model_id(
                Some("relay"),
                "deepseek-v4-pro",
                &["deepseek-v4-flash".into(), "deepseek-v4-pro".into()],
                false,
                &[],
            ),
            "relay"
        );
        // Grok Build-compatible relay: spawn bound the catalog id, so set_model
        // repeats it. Per-model sections are not consulted.
        assert_eq!(
            resolve_session_set_model_id(
                Some("beef-relay"),
                "grok-4.5",
                &["grok-4.6".into(), "grok-4.5".into()],
                true,
                &[GenericSectionBinding {
                    section_id: "beef-relay__grok-4-5".into(),
                    model_id: "grok-4.5".into(),
                }],
            ),
            "grok-4.5"
        );
        assert_eq!(
            resolve_session_set_model_id(
                Some("relay"),
                "grok-4.7",
                &["deepseek-v4-flash".into()],
                true,
                &[],
            ),
            "relay"
        );
        assert_eq!(
            resolve_session_set_model_id(None, "grok-4.7", &[], false, &[]),
            "grok-4.7"
        );
        // #1337 / #1394: a generic chat names the section whose `model` field
        // is the picked catalog id. Two chats do not share one section.
        // Without those sections, the provider id remains the safe send.
        let kiro_sections = [
            GenericSectionBinding {
                section_id: "kiro__auto".into(),
                model_id: "auto".into(),
            },
            GenericSectionBinding {
                section_id: "kiro__gpt-5-6-luna".into(),
                model_id: "gpt-5.6-luna".into(),
            },
            GenericSectionBinding {
                section_id: "kiro__gpt-5-6-sol".into(),
                model_id: "gpt-5.6-sol".into(),
            },
        ];
        assert_eq!(
            resolve_session_set_model_id(
                Some("kiro"),
                "gpt-5.6-luna",
                &["auto".into(), "gpt-5.6-luna".into(), "gpt-5.6-sol".into()],
                false,
                &kiro_sections,
            ),
            "kiro__gpt-5-6-luna"
        );
        assert_eq!(
            resolve_session_set_model_id(
                Some("kiro"),
                "kiro__gpt-5-6-luna",
                &[],
                false,
                &kiro_sections,
            ),
            "kiro__gpt-5-6-luna"
        );
        assert_eq!(
            resolve_session_set_model_id(
                Some("kiro"),
                "gpt-5.6-luna",
                &["auto".into(), "gpt-5.6-luna".into()],
                false,
                &[],
            ),
            "kiro"
        );
        let other_sections = [GenericSectionBinding {
            section_id: "other__gpt-5-6-sol".into(),
            model_id: "gpt-5.6-sol".into(),
        }];
        assert_eq!(
            resolve_session_set_model_id(
                Some("other"),
                "gpt-5.6-sol",
                &["sol".into(), "gpt-5.6-sol".into()],
                false,
                &other_sections,
            ),
            "other__gpt-5-6-sol"
        );
        assert!(provider_mutation_needs_agent_reload(true, "other", &active));
        assert!(provider_mutation_needs_agent_reload(
            false, "relay", &active
        ));
        assert!(!provider_mutation_needs_agent_reload(
            false, "other", &active
        ));
        let official = ProvidersListResult {
            active_source: "official".into(),
            active_provider_id: None,
            ..active.clone()
        };
        assert!(!provider_mutation_needs_agent_reload(
            false, "relay", &official
        ));
    }

    #[test]
    fn roundtrip_section_text() {
        let text = "";
        let text = append_section(
            text,
            "demo",
            &[
                ("model".into(), "m1".into()),
                ("base_url".into(), "https://ex/v1".into()),
                ("name".into(), "Demo".into()),
                ("api_key".into(), "sk-test".into()),
                ("api_backend".into(), "chat_completions".into()),
            ],
        );
        let text = set_models_default(&text, "demo");
        let sections = parse_model_sections(&text);
        assert_eq!(sections.len(), 1);
        assert_eq!(get_models_default(&text).as_deref(), Some("demo"));
        assert!(is_custom(&sections[0].fields));
    }

    #[test]
    fn app_models_roundtrip_and_normalize() {
        let list = normalize_provider_models(&[
            ProviderModelEntry::named(" deepseek-v4-flash ", "DeepSeek V4"),
            ProviderModelEntry::named("deepseek-v4-flash", "dup"),
            ProviderModelEntry::named("", "skip"),
            ProviderModelEntry::named("other", "  "),
        ]);
        assert_eq!(
            list,
            vec![
                ProviderModelEntry::named("deepseek-v4-flash", "DeepSeek V4"),
                ProviderModelEntry::named("other", "other"),
            ]
        );
        let json = encode_app_models(&list);
        let decoded = decode_app_models(Some(&json), "fallback", "Fallback");
        assert_eq!(decoded, list);
        assert_eq!(resolve_active_model(&list, "other"), "other");
        assert_eq!(resolve_active_model(&list, "missing"), "deepseek-v4-flash");
    }

    #[test]
    fn app_models_preserves_per_model_caps_and_efforts() {
        let list = normalize_provider_models(&[ProviderModelEntry {
            id: "vision".into(),
            name: "Vision".into(),
            context_window: Some(128_000),
            supports_vision: Some(true),
            supports_video: Some(true),
            efforts: vec![ProviderEffortEntry {
                id: "high".into(),
                name: "high".into(),
                is_default: true,
            }],
        }]);
        assert_eq!(list[0].context_window, Some(128_000));
        assert_eq!(list[0].supports_vision, Some(true));
        assert_eq!(list[0].supports_video, Some(true));
        assert_eq!(list[0].efforts[0].id, "high");
        let json = encode_app_models(&list);
        let decoded = decode_app_models(Some(&json), "fallback", "Fallback");
        assert_eq!(decoded, list);
        let legacy = decode_app_models(
            Some(r#"[{"id":"plain","name":"Plain"}]"#),
            "fallback",
            "Fallback",
        );
        assert_eq!(legacy[0].id, "plain");
        assert_eq!(legacy[0].context_window, None);
        assert!(legacy[0].efforts.is_empty());
    }

    #[test]
    fn parse_remote_models_reads_openrouter_caps() {
        let body = r#"{
            "data": [
                {
                    "id": "stealth/ox-alpha",
                    "owned_by": "openrouter",
                    "context_length": 1048576,
                    "architecture": {
                        "modality": "text+image->text",
                        "input_modalities": ["text", "image"]
                    }
                },
                {
                    "id": "video-model",
                    "context_window": 32000,
                    "architecture": { "input_modalities": ["text", "video"] }
                }
            ]
        }"#;
        let got = parse_remote_models_response("https://ex/v1/models".into(), body).unwrap();
        let ox = got
            .models
            .iter()
            .find(|m| m.id == "stealth/ox-alpha")
            .unwrap();
        assert_eq!(ox.context_window, Some(1_048_576));
        assert_eq!(ox.supports_vision, Some(true));
        let vid = got.models.iter().find(|m| m.id == "video-model").unwrap();
        assert_eq!(vid.context_window, Some(32_000));
        assert_eq!(vid.supports_video, Some(true));
    }

    #[test]
    fn quote_unquote_roundtrip_json_payload() {
        let models = vec![
            ProviderModelEntry::named("deepseek-v4-flash", "DeepSeek V4 Flash"),
            ProviderModelEntry::named("deepseek-v4-pro", "DeepSeek V4 Pro"),
        ];
        let efforts = vec![
            ProviderEffortEntry {
                id: "low".into(),
                name: "low".into(),
                is_default: false,
            },
            ProviderEffortEntry {
                id: "high".into(),
                name: "high".into(),
                is_default: true,
            },
            ProviderEffortEntry {
                id: "xhigh".into(),
                name: "xhigh".into(),
                is_default: false,
            },
            ProviderEffortEntry {
                id: "max".into(),
                name: "max".into(),
                is_default: false,
            },
        ];
        let models_json = encode_app_models(&models);
        let efforts_json = encode_app_efforts(&efforts);
        // Simulate TOML field write + read (quote → line value → unquote).
        let models_field = format!("app_models = {}", quote(&models_json));
        let efforts_field = format!("app_efforts = {}", quote(&efforts_json));
        let models_raw = models_field.split_once('=').unwrap().1.trim();
        let efforts_raw = efforts_field.split_once('=').unwrap().1.trim();
        let models_back = unquote(models_raw);
        let efforts_back = unquote(efforts_raw);
        assert_eq!(
            decode_app_models(Some(&models_back), "fallback", "fallback"),
            models
        );
        assert_eq!(decode_app_efforts(Some(&efforts_back)), efforts);

        // Full section round-trip through append + parse
        let text = append_section(
            "",
            "deepseek",
            &[
                ("model".into(), "deepseek-v4-flash".into()),
                ("base_url".into(), "https://api.deepseek.com/v1".into()),
                ("name".into(), "DeepSeek".into()),
                ("api_key".into(), "sk-test".into()),
                ("api_backend".into(), "chat_completions".into()),
                (APP_MODELS_KEY.into(), models_json),
                (APP_EFFORTS_KEY.into(), efforts_json),
            ],
        );
        let sections = parse_model_sections(&text);
        assert_eq!(sections.len(), 1);
        let s = &sections[0];
        let got_models =
            decode_app_models(s.fields.get(APP_MODELS_KEY).map(|x| x.as_str()), "x", "x");
        let got_efforts = decode_app_efforts(s.fields.get(APP_EFFORTS_KEY).map(|x| x.as_str()));
        assert_eq!(got_models, models);
        assert_eq!(got_efforts, efforts);
        assert_eq!(got_models[0].name, "DeepSeek V4 Flash");
        assert_eq!(
            got_efforts
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "high", "xhigh", "max"]
        );
    }

    #[test]
    fn append_prompt_round_trips_multiline_through_toml() {
        // Channel rules are free-form and often multi-line; the JSON-quoted
        // TOML value must survive a write → parse cycle unchanged.
        let prompt = "Always answer in Simplified Chinese.\nNever use emoji.";
        let text = append_section(
            "",
            "relay",
            &[
                ("model".into(), "m".into()),
                ("base_url".into(), "https://ex/v1".into()),
                (APP_APPEND_PROMPT_KEY.into(), prompt.into()),
            ],
        );
        // A raw newline would break the `key = value` line parser.
        assert!(!text.contains("Chinese.\nNever"), "must be escaped: {text}");
        let sections = parse_model_sections(&text);
        assert_eq!(sections.len(), 1);
        assert_eq!(
            sections[0]
                .fields
                .get(APP_APPEND_PROMPT_KEY)
                .map(|s| s.as_str()),
            Some(prompt)
        );
    }

    #[test]
    fn append_prompt_blank_is_dropped_not_stored() {
        // Empty box = no channel rules; the field must not reach config.toml.
        let text = append_section(
            "",
            "relay",
            &[
                ("model".into(), "m".into()),
                ("base_url".into(), "https://ex/v1".into()),
                (APP_APPEND_PROMPT_KEY.into(), String::new()),
            ],
        );
        assert!(!text.contains(APP_APPEND_PROMPT_KEY), "{text}");
    }

    #[test]
    fn append_prompt_explicit_clear_drops_key_and_update_replaces_it() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home =
            std::env::temp_dir().join(format!("grok-app-append-prompt-{}", uuid::Uuid::new_v4()));
        let previous_home = std::env::var("GROK_APP_HOME").ok();
        std::env::set_var("GROK_APP_HOME", &home);

        let outcome = (|| -> Result<(), String> {
            ensure_app_dirs().map_err(|e| e.to_string())?;
            let path = agent_config_toml();
            let before = "\
# keep-me
[models]
default = \"grok\"

[memory] # memory switch
enabled = false

[ui]
yolo = false

[model.demo] # my relay
model = \"demo-model\"
base_url = \"https://relay.example/v1\"
api_key = \"sk-channel-secret\"
api_backend = \"chat_completions\"
name = \"Demo\"
app_append_prompt = \"1. 结构化输出确保可读性\"
";
            write_text(&path, before)?;

            let updated = upsert_custom_provider(UpsertProviderInput {
                id: "demo".into(),
                model: "demo-model".into(),
                base_url: "https://relay.example/v1".into(),
                name: Some("Demo".into()),
                api_key: Some("sk-channel-secret".into()),
                api_backend: Some("chat_completions".into()),
                provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
                set_as_default: Some(false),
                create_only: Some(false),
                models: Some(vec![ProviderModelEntry::named("demo-model", "Demo")]),
                efforts: None,
                context_window: Some(128_000),
                base_url_full_path: Some(true),
                append_prompt: Some("2. 先给结论\n第二行".into()),
                supports_vision: Some(false),
                extra_headers: None,
            })?;
            let saved = updated
                .providers
                .iter()
                .find(|p| p.id == "demo")
                .ok_or_else(|| "demo provider missing after update".to_string())?;
            assert_eq!(saved.append_prompt.as_deref(), Some("2. 先给结论\n第二行"));
            let after_update = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
            assert!(
                !after_update.contains("结构化输出确保可读性"),
                "old prompt must be replaced:\n{after_update}"
            );
            assert_eq!(
                after_update.matches("[model.demo]").count(),
                1,
                "commented header must be replaced, not duplicated:\n{after_update}"
            );
            assert!(after_update.starts_with("# keep-me\n"), "{after_update}");
            assert!(
                after_update.contains("[memory] # memory switch"),
                "{after_update}"
            );
            assert!(after_update.contains("yolo = false"), "{after_update}");
            assert!(
                after_update.contains("api_key = \"sk-channel-secret\""),
                "{after_update}"
            );
            let i_keep = after_update.find("# keep-me").unwrap();
            let i_models = after_update.find("[models]").unwrap();
            let i_mem = after_update.find("[memory]").unwrap();
            let i_ui = after_update.find("[ui]").unwrap();
            assert!(
                i_keep < i_models && i_models < i_mem && i_mem < i_ui,
                "{after_update}"
            );

            let kept = upsert_custom_provider(UpsertProviderInput {
                id: "demo".into(),
                model: "demo-model".into(),
                base_url: "https://relay.example/v1".into(),
                name: Some("Demo".into()),
                api_key: None,
                api_backend: Some("chat_completions".into()),
                provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
                set_as_default: Some(false),
                create_only: Some(false),
                models: None,
                efforts: None,
                context_window: None,
                base_url_full_path: None,
                append_prompt: None,
                supports_vision: None,
                extra_headers: None,
            })?;
            let kept_prompt = kept
                .providers
                .iter()
                .find(|p| p.id == "demo")
                .and_then(|p| p.append_prompt.clone());
            assert_eq!(kept_prompt.as_deref(), Some("2. 先给结论\n第二行"));

            let cleared = upsert_custom_provider(UpsertProviderInput {
                id: "demo".into(),
                model: "demo-model".into(),
                base_url: "https://relay.example/v1".into(),
                name: Some("Demo".into()),
                api_key: None,
                api_backend: Some("chat_completions".into()),
                provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
                set_as_default: Some(false),
                create_only: Some(false),
                models: None,
                efforts: None,
                context_window: None,
                base_url_full_path: Some(true),
                append_prompt: Some(String::new()),
                supports_vision: None,
                extra_headers: Some(vec![]),
            })?;
            assert!(
                cleared
                    .providers
                    .iter()
                    .find(|p| p.id == "demo")
                    .and_then(|p| p.append_prompt.clone())
                    .is_none(),
                "empty append prompt must clear"
            );
            let after_clear = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
            assert!(
                !after_clear.contains("app_append_prompt"),
                "cleared key must be gone:\n{after_clear}"
            );
            assert!(
                !after_clear.contains("先给结论"),
                "cleared text must be gone:\n{after_clear}"
            );
            assert!(
                after_clear.contains("api_key = \"sk-channel-secret\""),
                "{after_clear}"
            );
            assert!(after_clear.contains("# keep-me"), "{after_clear}");
            assert!(
                after_clear.contains("[memory] # memory switch"),
                "{after_clear}"
            );
            assert!(after_clear.contains("yolo = false"), "{after_clear}");
            assert!(
                after_clear.contains("context_window = 128000"),
                "{after_clear}"
            );

            fn mask(raw: &str) -> String {
                raw.replace("sk-channel-secret", "sk-****")
            }
            eprintln!("--- append prompt BEFORE ---\n{}", mask(before));
            eprintln!(
                "--- append prompt AFTER UPDATE ---\n{}",
                mask(&after_update)
            );
            eprintln!("--- append prompt AFTER CLEAR ---\n{}", mask(&after_clear));
            Ok(())
        })();

        match previous_home {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
        outcome.expect("append prompt clear/update");
    }

    #[test]
    fn remove_section_handles_trailing_newline() {
        // File ends with `\n` — previously split('\n') vs lines() disagreed on len.
        let text = "\
[models]
default = \"deepseek\"

[model.deepseek]
model = \"deepseek-v4-flash\"
base_url = \"https://api.deepseek.com/v1\"
name = \"DeepSeek\"
api_key = \"sk-test\"
api_backend = \"chat_completions\"
app_models = \"[{\\\"id\\\":\\\"deepseek-v4-flash\\\",\\\"name\\\":\\\"Flash\\\"}]\"
";
        assert!(text.ends_with('\n'));
        let sections = parse_model_sections(text);
        let deep = sections
            .iter()
            .find(|s| s.id == "deepseek")
            .expect("section");
        // end must not exceed lines() length
        let n = text.lines().count();
        assert!(deep.end <= n, "end {} > lines {}", deep.end, n);

        let next = remove_section(text, "deepseek");
        assert!(
            !parse_model_sections(&next)
                .iter()
                .any(|s| s.id == "deepseek"),
            "section should be gone: {next}"
        );
        // Other content preserved
        assert!(next.contains("[models]"));
        assert!(next.contains("default"));
    }

    #[test]
    fn remove_section_last_section_without_trailing_newline() {
        let text = "\
[model.a]
model = \"m\"
base_url = \"https://ex/v1\"
name = \"A\"
api_key = \"k\"
api_backend = \"responses\"";
        let next = remove_section(text, "a");
        assert!(parse_model_sections(&next).is_empty());
    }

    #[test]
    fn app_efforts_normalize_and_roundtrip() {
        let list = normalize_provider_efforts(&[
            ProviderEffortEntry {
                id: " low ".into(),
                name: "Low".into(),
                is_default: false,
            },
            ProviderEffortEntry {
                id: "high".into(),
                name: "".into(),
                is_default: true,
            },
            ProviderEffortEntry {
                id: "high".into(),
                name: "dup".into(),
                is_default: true,
            },
            ProviderEffortEntry {
                id: "xhigh".into(),
                name: "xHigh".into(),
                is_default: false,
            },
            ProviderEffortEntry {
                id: "max".into(),
                name: "Max".into(),
                is_default: false,
            },
        ]);
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].id, "low");
        assert_eq!(list[1].id, "high");
        assert!(list[1].is_default);
        assert_eq!(list[1].name, "high");
        assert_eq!(list[2].id, "xhigh");
        assert_eq!(list[3].id, "max");
        let json = encode_app_efforts(&list);
        let decoded = decode_app_efforts(Some(&json));
        assert_eq!(decoded, list);
    }

    #[test]
    fn custom_provider_efforts_enable_cli_reasoning_effort() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home =
            std::env::temp_dir().join(format!("grok-app-provider-effort-{}", uuid::Uuid::new_v4()));
        let previous_home = std::env::var("GROK_APP_HOME").ok();
        std::env::set_var("GROK_APP_HOME", &home);

        let result = upsert_custom_provider(UpsertProviderInput {
            id: "custom_gateway".into(),
            model: "custom-reasoner".into(),
            base_url: "https://custom.example/v1".into(),
            name: Some("Custom Gateway".into()),
            api_key: Some("test-key".into()),
            api_backend: Some("responses".into()),
            provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
            set_as_default: Some(false),
            create_only: Some(true),
            models: Some(vec![ProviderModelEntry::named(
                "custom-reasoner",
                "Custom Reasoner",
            )]),
            efforts: Some(vec![ProviderEffortEntry {
                id: "xhigh".into(),
                name: "Extra high".into(),
                is_default: true,
            }]),
            context_window: None,
            base_url_full_path: Some(false),
            append_prompt: None,
            supports_vision: Some(false),
            extra_headers: None,
        })
        .and_then(|_| std::fs::read_to_string(agent_config_toml()).map_err(|e| e.to_string()));

        match previous_home {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);

        let config = result.expect("custom provider should be written");
        assert!(
            config.contains("supports_reasoning_effort = true"),
            "Grok Build must see the native capability gate:\n{config}"
        );
        assert!(
            !config.contains("supports_reasoning_effort = \"true\""),
            "Grok Build requires a TOML boolean, not a string:\n{config}"
        );
    }

    #[test]
    fn list_repairs_existing_custom_provider_reasoning_support() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!(
            "grok-app-provider-effort-repair-{}",
            uuid::Uuid::new_v4()
        ));
        let previous_home = std::env::var("GROK_APP_HOME").ok();
        std::env::set_var("GROK_APP_HOME", &home);

        let result = (|| -> Result<String, String> {
            ensure_app_dirs().map_err(|e| e.to_string())?;
            let path = agent_config_toml();
            write_text(
                &path,
                r#"[models]
default = "custom_gateway"

[model.custom_gateway]
model = "custom-reasoner"
base_url = "https://custom.example/v1"
api_key = "test-key"
api_backend = "responses"
app_efforts = "[{\"id\":\"xhigh\",\"name\":\"Extra high\",\"isDefault\":true}]"
"#,
            )?;
            list_custom_providers()?;
            std::fs::read_to_string(path).map_err(|e| e.to_string())
        })();

        match previous_home {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);

        let config = result.expect("existing provider should be repaired");
        assert!(
            config.contains("supports_reasoning_effort = true"),
            "existing App providers must be migrated without a manual re-save:\n{config}"
        );
    }

    #[test]
    fn context_window_roundtrips_through_toml() {
        // Write a context_window field, parse back, and verify the same
        // parse logic `build_list_result` uses (string → u64, filtered > 0).
        let text = append_section(
            "",
            "demo",
            &[
                ("model".into(), "m1".into()),
                ("base_url".into(), "https://ex/v1".into()),
                ("name".into(), "Demo".into()),
                ("api_key".into(), "sk-test".into()),
                ("api_backend".into(), "chat_completions".into()),
                ("context_window".into(), "1000000".into()),
            ],
        );
        // Grok Build requires a bare integer — never a quoted string (#538).
        assert!(
            text.contains("context_window = 1000000"),
            "expected bare integer, got:\n{text}"
        );
        assert!(
            !text.contains("context_window = \"1000000\""),
            "must not quote context_window:\n{text}"
        );
        let sections = parse_model_sections(&text);
        assert_eq!(sections.len(), 1);
        let s = &sections[0];
        assert!(is_custom(&s.fields));
        let cw = s
            .fields
            .get("context_window")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|n| *n > 0);
        assert_eq!(cw, Some(1000000));

        // Zero / missing → filtered to None (mirrors build_list_result semantics).
        let text0 = append_section(
            "",
            "demo0",
            &[
                ("model".into(), "m0".into()),
                ("base_url".into(), "https://ex/v1".into()),
                ("name".into(), "Demo0".into()),
                ("api_key".into(), "sk-test".into()),
                ("api_backend".into(), "chat_completions".into()),
                ("context_window".into(), "0".into()),
            ],
        );
        let s0 = parse_model_sections(&text0)[0].clone();
        let cw0 = s0
            .fields
            .get("context_window")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|n| *n > 0);
        assert_eq!(cw0, None);
    }

    #[test]
    fn repair_quoted_context_window_heals_legacy_string_writes() {
        let broken = r#"
[model.opencode-go]
model = "go"
base_url = "https://ex/v1"
name = "OpenCode"
api_key = "sk-test"
api_backend = "chat_completions"
context_window = "1000000"
"#;
        let fixed = repair_quoted_integer_fields(broken);
        assert!(fixed.contains("context_window = 1000000"));
        assert!(!fixed.contains("context_window = \"1000000\""));
        // Idempotent.
        assert_eq!(repair_quoted_integer_fields(&fixed), fixed);
        let s = parse_model_sections(&fixed)[0].clone();
        let cw = s
            .fields
            .get("context_window")
            .and_then(|v| v.parse::<u64>().ok());
        assert_eq!(cw, Some(1_000_000));
    }

    #[test]
    fn edit_without_context_window_keeps_integer_on_rewrite() {
        // Simulate: user set 1M, then GUI rewrites section for model/effort only.
        let mut text = append_section(
            "",
            "ch",
            &[
                ("model".into(), "m1".into()),
                ("base_url".into(), "https://ex/v1".into()),
                ("name".into(), "Ch".into()),
                ("api_key".into(), "sk".into()),
                ("api_backend".into(), "chat_completions".into()),
                ("context_window".into(), "1000000".into()),
            ],
        );
        // Rewrite like upsert with preserved context_window value from parse.
        let sections = parse_model_sections(&text);
        let cw = sections[0].fields.get("context_window").cloned().unwrap();
        text = remove_section(&text, "ch");
        text = append_section(
            &text,
            "ch",
            &[
                ("model".into(), "m2".into()),
                ("base_url".into(), "https://ex/v1".into()),
                ("name".into(), "Ch".into()),
                ("api_key".into(), "sk".into()),
                ("api_backend".into(), "chat_completions".into()),
                ("context_window".into(), cw),
            ],
        );
        assert!(
            text.contains("context_window = 1000000"),
            "rewrite must keep bare int:\n{text}"
        );
        assert!(!text.contains("context_window = \"1000000\""));
    }

    #[test]
    fn login_must_not_sync_oidc_into_custom_agent_home() {
        // grok login always writes ~/.grok/auth.json. Copying that into
        // agent-home while a custom relay is active makes the next spawn
        // send OIDC to the relay. Official stays the only route that
        // should receive the mirror.
        assert!(!should_sync_cli_auth_after_account_change(
            &ActiveRoute::Custom {
                id: "claudex".into()
            }
        ));
        assert!(should_sync_cli_auth_after_account_change(
            &ActiveRoute::Official
        ));
    }

    #[test]
    fn spawn_model_maps_app_models_id_when_route_still_official() {
        // #1000: picker stores app_models[].id; [models].default stays official.
        // --model must receive the TOML section id, not the catalog id.
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!(
            "grok-app-spawn-model-1000-{}",
            uuid::Uuid::new_v4()
        ));
        let previous_home = std::env::var("GROK_APP_HOME").ok();
        std::env::set_var("GROK_APP_HOME", &home);
        let _ = ensure_agent_home();

        let listed = upsert_custom_provider(UpsertProviderInput {
            id: "qwen38-local".into(),
            model: "qwen3.8-27b".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            name: Some("Qwen local".into()),
            api_key: Some("sk-test".into()),
            api_backend: Some("chat_completions".into()),
            provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
            set_as_default: Some(false),
            create_only: Some(true),
            models: Some(vec![
                ProviderModelEntry::named("qwen3.8-27b", "Qwen3.8 27B"),
                ProviderModelEntry::named("grok-4.7", "Grok 4.7"),
                ProviderModelEntry::named("grok-4.7-build-fast", "Grok 4.7 Fast"),
                ProviderModelEntry::named("grok-4.6", "Grok 4.6"),
            ]),
            efforts: None,
            context_window: None,
            base_url_full_path: None,
            append_prompt: None,
            supports_vision: None,
            extra_headers: None,
        })
        .expect("upsert");
        assert_eq!(listed.active_source, "official");

        assert_eq!(
            custom_provider_id_for_catalog_model("qwen3.8-27b").as_deref(),
            Some("qwen38-local")
        );
        assert_eq!(
            agent_spawn_model_id("qwen3.8-27b"),
            generic_model_section_id("qwen38-local", "qwen3.8-27b")
        );
        assert_eq!(
            session_set_model_id_for("qwen38-local", "qwen3.8-27b"),
            generic_model_section_id("qwen38-local", "qwen3.8-27b")
        );
        // Official catalog ids must not remap through a relay that also lists them.
        assert_eq!(agent_spawn_model_id("grok-4.6"), "grok-4.6");
        assert_eq!(agent_spawn_model_id("grok-4.7"), "grok-4.7");
        assert_eq!(
            agent_spawn_model_id("grok-4.7-build-fast"),
            "grok-4.7-build-fast"
        );
        // Bare section id on official route still falls back to catalog (legacy).
        assert_eq!(agent_spawn_model_id("qwen38-local"), OFFICIAL_CATALOG_MODEL);

        match previous_home {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn extra_headers_write_cli_inline_table() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!(
            "grok-app-provider-headers-{}",
            uuid::Uuid::new_v4()
        ));
        let previous_home = std::env::var("GROK_APP_HOME").ok();
        std::env::set_var("GROK_APP_HOME", &home);

        let listed = upsert_custom_provider(UpsertProviderInput {
            id: "agentrouter".into(),
            model: "claude-opus-4-6".into(),
            base_url: "https://agentrouter.org/v1".into(),
            name: Some("AgentRouter".into()),
            api_key: Some("sk-test".into()),
            api_backend: Some("chat_completions".into()),
            provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
            set_as_default: Some(false),
            create_only: Some(true),
            models: None,
            efforts: None,
            context_window: None,
            base_url_full_path: Some(false),
            append_prompt: None,
            supports_vision: Some(false),
            extra_headers: Some(vec![ProviderHeaderEntry {
                name: "Originator".into(),
                value: "codex_cli_rs".into(),
            }]),
        });

        let config = std::fs::read_to_string(agent_config_toml()).ok();
        match previous_home {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);

        let listed = listed.expect("upsert");
        assert_eq!(listed.providers[0].extra_headers.len(), 1);
        assert_eq!(listed.providers[0].extra_headers[0].name, "Originator");
        let config = config.expect("config");
        assert!(
            config.contains("extra_headers = {") && config.contains("\"Originator\""),
            "CLI extra_headers must be an inline table:\n{config}"
        );
        assert!(
            !config.contains("extra_headers = \"{"),
            "must not quote the table as a string:\n{config}"
        );
    }

    #[test]
    fn extra_headers_empty_list_clears_inline_table() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!(
            "grok-app-provider-headers-clear-{}",
            uuid::Uuid::new_v4()
        ));
        let previous_home = std::env::var("GROK_APP_HOME").ok();
        std::env::set_var("GROK_APP_HOME", &home);

        upsert_custom_provider(UpsertProviderInput {
            id: "agentrouter".into(),
            model: "claude-opus-4-6".into(),
            base_url: "https://agentrouter.org/v1".into(),
            name: Some("AgentRouter".into()),
            api_key: Some("sk-test".into()),
            api_backend: Some("chat_completions".into()),
            provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
            set_as_default: Some(false),
            create_only: Some(true),
            models: None,
            efforts: None,
            context_window: None,
            base_url_full_path: Some(false),
            append_prompt: None,
            supports_vision: Some(false),
            extra_headers: Some(vec![ProviderHeaderEntry {
                name: "Originator".into(),
                value: "codex_cli_rs".into(),
            }]),
        })
        .expect("create");

        let listed = upsert_custom_provider(UpsertProviderInput {
            id: "agentrouter".into(),
            model: "claude-opus-4-6".into(),
            base_url: "https://agentrouter.org/v1".into(),
            name: Some("AgentRouter".into()),
            api_key: None,
            api_backend: Some("chat_completions".into()),
            provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
            set_as_default: Some(false),
            create_only: Some(false),
            models: None,
            efforts: None,
            context_window: None,
            base_url_full_path: Some(false),
            append_prompt: None,
            supports_vision: Some(false),
            extra_headers: Some(vec![]),
        });
        let config = std::fs::read_to_string(agent_config_toml()).ok();
        match previous_home {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);

        let listed = listed.expect("clear");
        assert!(listed.providers[0].extra_headers.is_empty());
        let config = config.expect("config");
        assert!(
            !config.contains("extra_headers"),
            "empty list must drop extra_headers, not copy the old table:\n{config}"
        );
    }

    #[test]
    fn explicit_provider_pick_compares_effective_ids() {
        use SessionProviderPick::*;
        assert_eq!(
            session_provider_pick(false, Some("official"), Some("official")),
            SameRoute
        );
        assert_eq!(
            session_provider_pick(false, Some("relay-b"), Some("relay-b")),
            SameRoute
        );
        assert_eq!(
            session_provider_pick(false, Some("relay-b"), Some("official")),
            RouteChanged
        );
        assert_eq!(
            session_provider_pick(false, Some("official"), Some("relay-b")),
            RouteChanged
        );
        assert_eq!(
            session_provider_pick(false, Some("official"), None),
            SameRoute
        );
        assert_eq!(session_provider_pick(false, None, None), SameRoute);
    }

    #[test]
    fn ssh_pick_stays_official_and_drops_a_custom_provider() {
        use SessionProviderPick::*;
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "grok-app-ssh-pick-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("temp home");
        let previous = std::env::var_os("GROK_APP_HOME");
        std::env::set_var("GROK_APP_HOME", &tmp);
        let _ = crate::paths::ensure_app_dirs();

        assert_eq!(connect_route_id(true, Some("relay-b")), "official");
        assert_eq!(connect_route_id(true, None), "official");
        assert_eq!(connect_route_id(false, Some("relay-b")), "relay-b");

        // Official model on an SSH chat: never a route change, even if the row
        // still has a custom id or the stored id is empty.
        assert_eq!(
            session_provider_pick(true, None, Some("official")),
            SameRoute
        );
        assert_eq!(
            session_provider_pick(true, Some("relay-b"), Some("official")),
            SameRoute
        );
        assert_eq!(
            session_provider_pick(true, Some(""), Some("official")),
            SameRoute
        );
        let official = composer_provider_pick(true, None, Some("official"), Some("grok-4.7"));
        assert!(!official.route_changed);
        assert_eq!(official.provider_to_persist.as_deref(), Some("official"));
        assert_eq!(official.set_model_id.as_deref(), Some("grok-4.7"));
        let from_custom_row =
            composer_provider_pick(true, Some("relay-b"), Some("official"), Some("grok-4.5"));
        assert!(!from_custom_row.route_changed);
        assert_eq!(from_custom_row.set_model_id.as_deref(), Some("grok-4.5"));

        // Custom provider on SSH: no respawn, no persisted custom id, no set_model.
        assert_eq!(
            session_provider_pick(true, None, Some("relay-b")),
            SameRoute
        );
        assert_eq!(
            session_provider_pick(true, Some("official"), Some("relay-b")),
            SameRoute
        );
        let custom = composer_provider_pick(true, None, Some("relay-b"), Some("deepseek-v4-flash"));
        assert!(!custom.route_changed);
        assert!(custom.provider_to_persist.is_none());
        assert!(custom.set_model_id.is_none());
        let custom_id_as_model =
            composer_provider_pick(true, Some("official"), Some("relay-b"), Some("relay-b"));
        assert!(custom_id_as_model.provider_to_persist.is_none());
        assert!(custom_id_as_model.set_model_id.is_none());

        // Same cells locally still respawn and still send the model on a real switch.
        let local_switch = composer_provider_pick(
            false,
            Some("official"),
            Some("relay-b"),
            Some("deepseek-v4-flash"),
        );
        assert!(local_switch.route_changed);
        assert_eq!(local_switch.provider_to_persist.as_deref(), Some("relay-b"));
        assert!(local_switch.set_model_id.is_none());
        let local_same =
            composer_provider_pick(false, Some("official"), Some("official"), Some("grok-4.5"));
        assert!(!local_same.route_changed);
        assert_eq!(local_same.set_model_id.as_deref(), Some("grok-4.5"));

        match previous {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn app_models_toml(entries: &[(&str, &str)]) -> String {
        let models: Vec<ProviderModelEntry> = entries
            .iter()
            .map(|(id, name)| ProviderModelEntry::named(*id, *name))
            .collect();
        format_toml_field_value(APP_MODELS_KEY, &encode_app_models(&models))
    }

    fn field_of(text: &str, section_id: &str, key: &str) -> Option<String> {
        parse_model_sections(text)
            .into_iter()
            .find(|s| s.id == section_id)
            .and_then(|s| s.fields.get(key).cloned())
    }

    #[test]
    fn slug_model_id_keeps_case_and_replaces_separators() {
        assert_eq!(slug_model_id("GLM-A"), "GLM-A");
        assert_eq!(slug_model_id("glm-a"), "glm-a");
        assert_ne!(slug_model_id("GLM-A"), slug_model_id("glm-a"));
        assert_eq!(slug_model_id("z-ai/glm-5.3"), "z-ai-glm-5-3");
        assert_eq!(slug_model_id("glm/b"), "glm-b");
        assert_eq!(slug_model_id("   "), "model");
        assert_eq!(generic_model_section_id("zhipu", "glm-a"), "zhipu__glm-a");
        assert_eq!(
            generic_model_section_id("qwen38-local", "qwen3.8-27b"),
            "qwen38-local__qwen3-8-27b"
        );
        let long = "a".repeat(80);
        let slug = slug_model_id(&long);
        assert!(slug.len() <= 48, "{slug}");
        assert!(slug.starts_with("aaaa"));
    }

    #[test]
    fn sync_generic_model_sections_is_idempotent_and_keeps_hand_written_text() {
        let app_models =
            app_models_toml(&[("glm-a", "GLM A"), ("glm/b", "GLM B"), ("glm-b", "GLM B2")]);
        let before = format!(
            r#"# user comment

[models]
default = "zhipu"

[model.hand]
model = "keep-me"
base_url = "https://hand.example/v1"
api_key = "sk-hand"
name = "Hand"

[model.zhipu]
model = "glm-a"
base_url = "https://open.bigmodel.cn/api/paas/v4"
api_key = "sk-z"
name = "智谱"
api_backend = "chat_completions"
context_window = 128000
app_provider_mode = "generic"
app_models = {app_models}

[model.zhipu__gone]
model = "gone"
base_url = "https://open.bigmodel.cn/api/paas/v4"
name = "Gone"
api_key = "sk-z"
api_backend = "chat_completions"
app_provider_mode = "generic"
app_parent_provider = "zhipu"
"#
        );
        let once = sync_generic_model_sections_in_text(&before);
        let twice = sync_generic_model_sections_in_text(&once);
        assert_eq!(once, twice, "migration must be idempotent:\n{twice}");
        assert!(once.contains("# user comment"));
        assert!(once.find("[model.hand]").unwrap() < once.find("[model.zhipu]").unwrap());
        assert_eq!(get_models_default(&once).as_deref(), Some("zhipu"));
        assert_eq!(field_of(&once, "hand", "model").as_deref(), Some("keep-me"));
        assert_eq!(field_of(&once, "zhipu", "model").as_deref(), Some("glm-a"));
        assert!(field_of(&once, "zhipu", APP_PARENT_PROVIDER_KEY).is_none());
        assert!(field_of(&once, "zhipu", APP_MODELS_KEY).is_some());
        assert!(parse_model_sections(&once)
            .iter()
            .all(|s| s.id != "zhipu__gone"));
        assert_eq!(
            field_of(&once, "zhipu__glm-a", "model").as_deref(),
            Some("glm-a")
        );
        assert_eq!(
            field_of(&once, "zhipu__glm-a", APP_PARENT_PROVIDER_KEY).as_deref(),
            Some("zhipu")
        );
        assert_eq!(
            field_of(&once, "zhipu__glm-b", "model").as_deref(),
            Some("glm/b")
        );
        assert_eq!(
            field_of(&once, "zhipu__glm-b-2", "model").as_deref(),
            Some("glm-b")
        );
        assert_eq!(
            field_of(&once, "hand__keep-me", APP_PARENT_PROVIDER_KEY).as_deref(),
            Some("hand")
        );
        let listed = build_list_result(std::path::PathBuf::new(), std::path::PathBuf::new(), &once);
        assert_eq!(
            listed
                .providers
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            vec!["hand", "zhipu"]
        );
    }

    #[test]
    fn sync_generic_model_sections_does_not_clobber_a_foreign_section() {
        let app_models = app_models_toml(&[("glm-b", "B")]);
        let before = format!(
            r#"# leave this section alone
[model.zhipu__glm-b]
model = "do-not-touch"
name = "foreign"

[model.zhipu]
model = "glm-b"
base_url = "https://z.example/v1"
api_key = "sk"
name = "智谱"
api_backend = "chat_completions"
app_models = {app_models}
"#
        );
        let once = sync_generic_model_sections_in_text(&before);
        let twice = sync_generic_model_sections_in_text(&once);
        assert_eq!(once, twice);
        assert_eq!(
            field_of(&once, "zhipu__glm-b", "model").as_deref(),
            Some("do-not-touch")
        );
        assert!(field_of(&once, "zhipu__glm-b", APP_PARENT_PROVIDER_KEY).is_none());
        assert_eq!(
            field_of(&once, "zhipu__glm-b-2", "model").as_deref(),
            Some("glm-b")
        );
        assert_eq!(
            field_of(&once, "zhipu__glm-b-2", APP_PARENT_PROVIDER_KEY).as_deref(),
            Some("zhipu")
        );
        assert!(once.contains("# leave this section alone"));
    }

    #[test]
    fn sync_generic_model_sections_leaves_proxy_channels_alone() {
        let app_models = app_models_toml(&[("grok-4.6", "Grok 4.6"), ("grok-4.5", "Grok 4.5")]);
        let before = format!(
            r#"[model.proxy]
model = "grok-4.6"
base_url = "https://relay.example/v1"
api_key = "sk"
name = "Proxy"
api_backend = "responses"
app_provider_mode = "grok_build_proxy"
app_models = {app_models}

[model.proxy__old]
model = "old"
base_url = "https://relay.example/v1"
name = "Old"
app_parent_provider = "proxy"
"#
        );
        let once = sync_generic_model_sections_in_text(&before);
        let twice = sync_generic_model_sections_in_text(&once);
        assert_eq!(once, twice);
        assert!(!once.contains(APP_PARENT_PROVIDER_KEY));
        assert!(parse_model_sections(&once)
            .iter()
            .all(|s| s.id != "proxy__old"));
        assert_eq!(
            field_of(&once, "proxy", "model").as_deref(),
            Some("grok-4.6")
        );
    }

    #[test]
    fn generic_model_sections_round_trip_on_agent_home() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!(
            "grok-app-generic-sections-{}",
            uuid::Uuid::new_v4()
        ));
        let previous = std::env::var_os("GROK_APP_HOME");
        std::env::set_var("GROK_APP_HOME", &home);
        let _ = std::fs::create_dir_all(home.join("agent-home"));
        let prelude = "# user comment\n\n[model.hand]\nmodel = \"keep-me\"\nbase_url = \"https://hand.example/v1\"\napi_key = \"sk-hand\"\nname = \"Hand\"\n";
        std::fs::write(agent_config_toml(), prelude).expect("seed");

        let listed = upsert_custom_provider(UpsertProviderInput {
            id: "zhipu".into(),
            model: "glm-a".into(),
            base_url: "https://open.bigmodel.cn/api/paas/v4".into(),
            name: Some("智谱".into()),
            api_key: Some("sk-z".into()),
            api_backend: Some("chat_completions".into()),
            provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
            set_as_default: Some(false),
            create_only: Some(true),
            models: Some(vec![
                ProviderModelEntry::named("glm-a", "GLM A"),
                ProviderModelEntry::named("glm/b", "GLM B"),
            ]),
            efforts: None,
            context_window: None,
            base_url_full_path: Some(true),
            append_prompt: None,
            supports_vision: None,
            extra_headers: None,
        })
        .expect("upsert");
        assert!(listed.providers.iter().any(|p| p.id == "zhipu"));
        assert!(listed.providers.iter().all(|p| p.id != "zhipu__glm-b"));

        let after = std::fs::read_to_string(agent_config_toml()).expect("config");
        assert!(after.contains("# user comment"));
        assert_eq!(
            field_of(&after, "hand", "model").as_deref(),
            Some("keep-me")
        );
        assert_eq!(
            field_of(&after, "zhipu__glm-a", "model").as_deref(),
            Some("glm-a")
        );
        assert_eq!(
            field_of(&after, "zhipu__glm-b", "model").as_deref(),
            Some("glm/b")
        );
        assert_eq!(session_set_model_id_for("zhipu", "glm/b"), "zhipu__glm-b");
        assert_eq!(
            session_set_model_id_for("zhipu", "zhipu__glm-a"),
            "zhipu__glm-a"
        );
        assert_eq!(session_set_model_id_for("zhipu", "not-a-model"), "zhipu");
        assert_eq!(session_set_model_id_for("zhipu", ""), "zhipu");

        let again = list_custom_providers().expect("list");
        let reread = std::fs::read_to_string(agent_config_toml()).expect("config");
        assert_eq!(after, reread, "second list must not rewrite agent-home");
        assert_eq!(again.providers.len(), listed.providers.len());

        upsert_custom_provider(UpsertProviderInput {
            id: "zhipu".into(),
            model: "glm-a".into(),
            base_url: "https://open.bigmodel.cn/api/paas/v4".into(),
            name: Some("智谱".into()),
            api_key: None,
            api_backend: Some("chat_completions".into()),
            provider_mode: Some(PROVIDER_MODE_GENERIC.into()),
            set_as_default: Some(false),
            create_only: Some(false),
            models: Some(vec![ProviderModelEntry::named("glm-a", "GLM A")]),
            efforts: None,
            context_window: None,
            base_url_full_path: Some(true),
            append_prompt: None,
            supports_vision: None,
            extra_headers: None,
        })
        .expect("drop glm/b");
        let dropped = std::fs::read_to_string(agent_config_toml()).expect("config");
        assert!(parse_model_sections(&dropped)
            .iter()
            .all(|s| s.id != "zhipu__glm-b"));
        assert_eq!(
            field_of(&dropped, "zhipu__glm-a", "model").as_deref(),
            Some("glm-a")
        );
        assert_eq!(session_set_model_id_for("zhipu", "glm/b"), "zhipu");

        remove_custom_provider("zhipu").expect("remove");
        let removed = std::fs::read_to_string(agent_config_toml()).expect("config");
        assert!(parse_model_sections(&removed)
            .iter()
            .all(|s| s.id != "zhipu"));
        assert!(parse_model_sections(&removed).iter().all(|s| s
            .fields
            .get(APP_PARENT_PROVIDER_KEY)
            .map(String::as_str)
            != Some("zhipu")));
        assert_eq!(
            field_of(&removed, "hand", "model").as_deref(),
            Some("keep-me")
        );

        upsert_custom_provider(UpsertProviderInput {
            id: "beef-relay".into(),
            model: "grok-4.6".into(),
            base_url: "https://relay.example/v1".into(),
            name: Some("Beef".into()),
            api_key: Some("sk".into()),
            api_backend: Some("responses".into()),
            provider_mode: Some(PROVIDER_MODE_GROK_BUILD_PROXY.into()),
            set_as_default: Some(false),
            create_only: Some(true),
            models: Some(vec![
                ProviderModelEntry::named("grok-4.6", "Grok 4.6"),
                ProviderModelEntry::named("grok-4.5", "Grok 4.5"),
            ]),
            efforts: None,
            context_window: None,
            base_url_full_path: None,
            append_prompt: None,
            supports_vision: None,
            extra_headers: None,
        })
        .expect("proxy");
        let proxy = std::fs::read_to_string(agent_config_toml()).expect("config");
        assert!(!proxy.contains("app_parent_provider = \"beef-relay\""));
        assert_eq!(
            session_set_model_id_for("beef-relay", "grok-4.5"),
            "grok-4.5"
        );

        match previous {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
