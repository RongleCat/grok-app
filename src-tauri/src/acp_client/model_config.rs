//! Grok Build 2.x can ignore --reasoning-effort in its background service.
//! Bind the requested effort to this process's advertised models, never to an
//! account-wide snapshot (another provider can have the very same model id).
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Default)]
pub(super) struct Effort {
    requested: Option<String>,
    supported: OnceLock<HashSet<String>>,
}

impl Effort {
    pub(super) fn new(requested: Option<&str>) -> Self {
        Self {
            requested: requested
                .map(str::trim)
                .filter(|s| super::is_spawnable_reasoning_effort(s))
                .map(str::to_owned),
            ..Default::default()
        }
    }

    pub(super) fn spawn_flag(&self, version: Option<&str>, custom: bool) -> Option<&str> {
        // Keep the legacy path for custom channels with their own effort ids.
        self.requested
            .as_deref()
            .filter(|_| custom || !version.is_some_and(crate::cli_unified::is_unified))
    }

    pub(super) fn initialize(&self, version: Option<&str>, init: &Value) {
        let Some(effort) = self.requested.as_deref() else {
            return;
        };
        if !version.is_some_and(crate::cli_unified::is_unified) {
            return;
        }
        self.supported.get_or_init(|| {
            init.pointer("/_meta/modelState/availableModels")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|model| {
                    let id = model["modelId"].as_str()?;
                    let meta = &model["_meta"];
                    if id == "default" || meta["hidden"] == true || model["hidden"] == true {
                        return None;
                    }
                    meta.get("reasoningEfforts")
                        .or_else(|| meta.get("reasoning_efforts"))?
                        .as_array()?
                        .iter()
                        .any(|slot| slot["id"] == effort)
                        .then(|| id.to_owned())
                })
                .collect()
        });
    }

    pub(super) fn for_model(&self, model: &str) -> Option<&str> {
        self.requested.as_deref().filter(|_| {
            self.supported
                .get()
                .is_some_and(|models| models.contains(model.trim()))
        })
    }
}

pub(super) fn params(
    session: &str,
    model: &str,
    window: Option<u64>,
    effort: Option<&str>,
) -> Value {
    let mut request = json!({"sessionId":session, "modelId": model});
    if let Some(window) = window {
        request["_meta"]["contextWindow"] = json!(window);
    }
    if let Some(effort) = effort {
        request["_meta"]["reasoningEffort"] = json!(effort);
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_apply_advertised_efforts_on_the_current_process() {
        let init = json!({"_meta":{"modelState":{"availableModels":[
            {"modelId":"default"},
            {"modelId":"grok-4.7", "_meta":{"reasoningEfforts":[{"id":"low"},{"id":"xhigh"}]}},
            {"modelId":"fast","_meta":{"reasoningEfforts":[{"id":"low"}]}},
            {"modelId":"hidden","_meta":{"hidden":true,"reasoningEfforts":[{"id":"xhigh"}]}}
        ]}}});
        let effort = Effort::new(Some(" xhigh "));
        assert_eq!(effort.spawn_flag(Some("2.0.25"), false), None);
        assert_eq!(effort.spawn_flag(Some("2.0.25"), true), Some("xhigh"));
        assert_eq!(effort.for_model("grok-4.7"), None);
        effort.initialize(Some("2.0.25"), &init);
        assert_eq!(effort.for_model("grok-4.7"), Some("xhigh"));
        for model in ["default", "fast", "hidden", "custom"] {
            assert_eq!(effort.for_model(model), None);
        }
        let legacy = Effort::new(Some("low"));
        legacy.initialize(Some("1.0.116"), &init);
        assert_eq!(legacy.spawn_flag(Some("1.0.116"), false), Some("low"));
        assert_eq!(legacy.for_model("grok-4.7"), None);
        assert_eq!(Effort::new(Some("-arg")).spawn_flag(None, true), None);
    }

    #[test]
    fn combine_initial_window_and_effort_but_preserve_effort_on_window_changes() {
        assert_eq!(
            params("s", "m", Some(500000), Some("low")),
            json!({"sessionId":"s","modelId":"m","_meta":{"contextWindow":500000,"reasoningEffort":"low"}})
        );
        assert_eq!(
            params("s", "m", Some(256000), None)["_meta"],
            json!({"contextWindow":256000})
        );
        assert_eq!(
            params("s", "m", None, Some("none"))["_meta"],
            json!({"reasoningEffort":"none"})
        );
        assert_eq!(
            params("s", "m", None, None),
            json!({"sessionId":"s","modelId":"m"})
        );
    }

    // Explicit opt-in. Creates an empty official session, never sends a prompt.
    #[tokio::test]
    #[ignore = "requires signed-in Grok Build 2.x with grok-4.7 and an isolated GROK_APP_HOME"]
    async fn installed_unified_effort_and_window() {
        use super::super::{AcpClient, SpawnOptions};
        let model = "grok-4.7";
        let home =
            std::path::PathBuf::from(std::env::var_os("GROK_APP_HOME").expect("isolated home"));
        let cwd = home.join("empty-project");
        std::fs::create_dir_all(&cwd).unwrap();
        let (client, _events) = AcpClient::spawn_with_home(
            which::which("grok").unwrap(),
            cwd,
            "shared",
            SpawnOptions {
                model_id: Some(model.into()),
                effort: Some("low".into()),
                route_provider_id: Some(crate::providers::SESSION_PROVIDER_OFFICIAL.into()),
                empty_mcp_servers: true,
                use_app_director_rules: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let result: Result<_, String> = async {
            let sid = client
                .initialize_and_new_session()
                .await
                .map_err(|e| e.message)?;
            client
                .set_model_on_connect(&sid, model, Some(500000))
                .await?;
            let mut received = Vec::new();
            for window in [500000, 256000] {
                if window == 256000 {
                    client.set_context_window_for(&sid, model, window).await?;
                }
                // Omitting both options preserves the session's current choices.
                let echo = client
                    .request("session/set_model", params(&sid, model, None, None))
                    .await?;
                let row = echo
                    .pointer("/_meta/modelState/availableModels")
                    .and_then(Value::as_array)
                    .and_then(|rows| rows.iter().find(|m| m["modelId"] == model))
                    .ok_or("no model echo")?;
                let meta = &row["_meta"];
                // 2.x removes the override on returning to the model default.
                let selected = meta["contextWindow"]
                    .as_u64()
                    .or_else(|| meta["totalContextTokens"].as_u64())
                    .ok_or("no window echo")?;
                received.push((meta["reasoningEffort"].clone(), selected));
            }
            Ok(received)
        }
        .await;
        client.kill().await;
        assert_eq!(
            result.unwrap(),
            vec![(json!("low"), 500000), (json!("low"), 256000)]
        );
    }
}
