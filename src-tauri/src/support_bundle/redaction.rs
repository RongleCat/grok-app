//! A single snapshot per export. Preserve JSON structure and log line boundaries.
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const MASK: &str = "[REDACTED]";
// Mask the full header. Cookie values can contain multiple semicolons, and
// authorization schemes are not restricted to Bearer and Basic.
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(\b(?:cookie|authorization)["']?[ \t]*[:=])[^\r\n]*"#).unwrap()
});
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)(?:\b(?:sk-|xai-|gh[pousr]_|github_pat_)[a-z0-9._~+/=-]{8,}"#,
        r#"|\b(?:bearer|basic)[ \t]+[a-z0-9._~+/=-]+"#,
        r#"|[a-z][a-z0-9+.-]*://[^\s/?#@]+@)"#
    ))
    .unwrap()
});
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)((?:api[-_]?key|password|passwd|token|secret|private[-_]?key)"#,
        r#"["']?[ \t]*[:=][ \t]*|--(?:api-key|password|(?:access-)?token|secret)[ \t]+)("(?:\\.|[^"\\\n])*"|'[^'\n]*'|[^\s,;&}\]]+)"#
    ))
    .unwrap()
});

fn collect_keys(value: &toml::Value, keys: &mut Vec<String>) {
    match value {
        toml::Value::Array(items) => items.iter().for_each(|v| collect_keys(v, keys)),
        toml::Value::Table(table) => {
            for (name, value) in table {
                if name == "api_key" {
                    if let Some(key) = value.as_str() {
                        keys.push(key.to_owned());
                    }
                } else {
                    collect_keys(value, keys);
                }
            }
        }
        _ => {}
    }
}

// Custom providers use App agent-home even when official sessions are shared.
fn provider_keys(home: &std::path::Path, app_home: &std::path::Path) -> Vec<String> {
    let mut keys = Vec::new();
    for dir in [Some(home), (app_home != home).then_some(app_home)]
        .into_iter()
        .flatten()
    {
        if let Ok(raw) = std::fs::read_to_string(dir.join("config.toml")) {
            if let Ok(config) = toml::from_str(&raw) {
                collect_keys(&config, &mut keys);
            } else {
                for line in raw.lines() {
                    if let Some((key, value)) = line.split_once('=') {
                        if key.trim().trim_matches('"') == "api_key" {
                            keys.push(value.trim().trim_matches(['"', '\'']).to_owned());
                        }
                    }
                }
            }
        }
    }
    keys
}

#[derive(Default)]
pub(super) struct Redactor {
    keys: Vec<String>,
}

impl Redactor {
    pub fn new() -> Self {
        let s = crate::store::load_secrets();
        let home =
            crate::paths::resolve_agent_grok_home(&crate::store::load_settings().session_data_mode);
        let mut keys = provider_keys(&home, &crate::paths::agent_home_dir());
        keys.extend(
            [
                s.official_api_key,
                s.relay_api_key,
                s.pexels_api_key,
                s.stt_custom_api_key,
            ]
            .into_iter()
            .flatten(),
        );
        keys.extend(s.stt_custom_api_keys.into_values());
        keys.retain(|s| !s.is_empty());
        keys.sort_unstable_by_key(|s| std::cmp::Reverse(s.len()));
        keys.dedup();
        Self { keys }
    }

    pub fn text(&self, input: &str) -> String {
        if self.keys.iter().any(|key| input == key) {
            return MASK.into();
        }
        self.inline(input)
    }

    fn inline(&self, input: &str) -> String {
        let headers = HEADER.replace_all(input, "$1[REDACTED]");
        let credentials = CREDENTIAL.replace_all(&headers, MASK);
        let mut result = ASSIGNMENT
            .replace_all(&credentials, "$1[REDACTED]")
            .into_owned();
        // A one-letter placeholder used by local providers must not corrupt
        // every field name and expand the journal several times over.
        for key in self.keys.iter().filter(|k| k.len() >= 8) {
            if result.contains(key) {
                result = result.replace(key, MASK);
            }
        }
        result
    }

    pub fn message(&self, m: &mut crate::store::ChatMessageStored) {
        let clean = |s: &mut String| *s = self.text(s);
        clean(&mut m.id);
        clean(&mut m.role);
        clean(&mut m.content);
        if let Some(text) = &mut m.thought {
            clean(text);
        }
        if let Some(marker) = &mut m.marker {
            clean(marker);
        }
        for attachment in m.attachments.iter_mut().flatten() {
            clean(&mut attachment.path);
            clean(&mut attachment.name);
        }
    }

    pub fn scrub(&self, value: &mut Value) {
        match value {
            Value::String(s) => *s = self.text(s),
            Value::Array(rows) => rows.iter_mut().for_each(|row| self.scrub(row)),
            Value::Object(map) => {
                for (name, mut v) in std::mem::take(map) {
                    let key = name.to_ascii_lowercase().replace(['_', '-'], "");
                    if [
                        "apikey",
                        "apikeys",
                        "authorization",
                        "cookie",
                        "password",
                        "passwd",
                        "secret",
                        "token",
                        "privatekey",
                        "credentials",
                    ]
                    .iter()
                    .any(|suffix| key.ends_with(suffix))
                        && !matches!(v, Value::Bool(_) | Value::Null)
                    {
                        v = Value::String(MASK.to_string());
                    } else {
                        self.scrub(&mut v);
                    }
                    map.insert(self.inline(&name), v);
                }
            }
            _ => {}
        }
    }

    pub fn json(&self, raw: &str) -> String {
        let Ok(mut value) = serde_json::from_str::<Value>(raw) else {
            return r#"{"omitted":"invalid JSON"}"#.to_string();
        };
        self.scrub(&mut value);
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_mode_includes_both_provider_configs() {
        let shared = tempfile::tempdir().unwrap();
        let custom = tempfile::tempdir().unwrap();
        for (dir, value) in [(&shared, "private-one"), (&custom, "private-two")] {
            std::fs::write(
                dir.path().join("config.toml"),
                format!("[model.abc]\napi_key = '{value}' # comment\n"),
            )
            .unwrap();
        }
        let r = Redactor {
            keys: provider_keys(shared.path(), custom.path()),
        };
        assert_eq!(
            r.text("private-one and private-two"),
            "[REDACTED] and [REDACTED]"
        );
    }

    #[test]
    fn scrub_structured_and_inline_values_preserving_metrics_and_whitespace() {
        let r = Redactor {
            keys: vec!["unusual-value".into(), "a".into()],
        };
        let mut payload = serde_json::json!({
            "a":"a", "assignment":"password=SENSITIVE", "access_token":"SENSITIVE", "env":{"XAI_API_KEY":"SENSITIVE"},
            "headers":"Cookie: id=SENSITIVE; refresh=SENSITIVE\nProxy-Authorization: Token SENSITIVE\n--token SENSITIVE --api-key 'SENSITIVE value'",
            "totalTokens":92,"hasApiKey":true,
            "log":"line  one\nAuthorization: Bearer SENSITIVE-10.9\npassword=\"SENSITIVE includes spaces\"\nend",
            "urls":["https://me:SENSITIVE@proxy:3128","?token=SENSITIVE&foo=1","unusual-value"]
        });
        r.scrub(&mut payload);
        assert!(!payload.to_string().contains("SENSITIVE"));
        assert!(!payload.to_string().contains("unusual-value"));
        assert_eq!(payload["a"], MASK);
        assert_eq!(payload["totalTokens"], 92);
        assert_eq!(payload["hasApiKey"], true);
        assert!(payload["log"].as_str().unwrap().starts_with("line  one\n"));
        assert!(payload["urls"][1].as_str().unwrap().ends_with("&foo=1"));
    }
}
