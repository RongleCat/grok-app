//! Fast is a boolean option of a particular ACP model, not a model identifier.
//! Only process-local capability data and session-scoped receipts are authoritative.
use super::AcpClient;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FastMode {
    pub model_id: String,
    pub enabled: bool,
}

fn option<'a>(options: &'a Value, id: &str) -> Option<&'a Value> {
    let mut rows = options.as_array()?.iter().filter(|row| row["id"] == id);
    let row = rows.next()?;
    rows.next().is_none().then_some(row)
}

pub(crate) fn supports_fast_model(row: &Value) -> bool {
    let meta = &row["_meta"];
    let Some(fast) = option(&meta["modelOptions"], "fast") else {
        return false;
    };
    row["modelId"]
        .as_str()
        .is_some_and(|id| !id.trim().is_empty() && id.trim() != "default")
        && row["hidden"] != true
        && meta["hidden"] != true
        && fast["hidden"] != true
        && fast["kind"] == "boolean"
        && fast["values"].as_array().is_some_and(|values| {
            ["true", "false"]
                .iter()
                .all(|v| values.iter().any(|slot| slot["value"] == *v))
        })
}

fn accepted(result: &Value) -> bool {
    result["success"] != false && result["ok"] != false && result["error"].is_null()
}

fn receipt(result: &Value) -> Option<(&str, &str)> {
    if !accepted(result) {
        return None;
    }
    let options = &result["configOptions"];
    Some((
        option(options, "model")?["currentValue"].as_str()?,
        option(options, "fast")?["currentValue"].as_str()?,
    ))
}

#[derive(Default)]
pub(super) struct FastSettings {
    models: OnceLock<HashSet<String>>,
    // Unknown/malformed options must not be treated like a pre-Fast CLI.
    seen_fast: AtomicBool,
    // A single entry bounds memory even when the process serves many chats.
    // Never infer the session's current value from initialize's defaults.
    standard: Mutex<Option<(String, String)>>,
}

impl FastSettings {
    pub(super) fn initialize(&self, init: &Value) {
        self.models.get_or_init(|| {
            init.pointer("/_meta/modelState/availableModels")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .inspect(|row| self.note_option(&row["_meta"]["modelOptions"]))
                .filter(|row| supports_fast_model(row))
                .filter_map(|row| row["modelId"].as_str().map(|s| s.trim().to_owned()))
                .collect()
        });
    }

    fn note_option(&self, options: &Value) {
        if options
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == "fast"))
        {
            self.seen_fast.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn invalidate(&self, sid: Option<&str>) {
        let mut cached = self.standard.lock();
        if sid.is_none_or(|sid| cached.as_ref().is_some_and(|(id, _)| id == sid)) {
            *cached = None;
        }
    }

    fn is_standard(&self, sid: &str, model: &str) -> bool {
        self.standard
            .lock()
            .as_ref()
            .is_some_and(|(id, selected)| id == sid && selected == model)
    }

    pub(super) fn on_update(&self, sid: Option<&str>, params: &Value) {
        let update = params.get("update").unwrap_or(params);
        let kind = update
            .get("sessionUpdate")
            .or_else(|| update.get("session_update"));
        match kind.and_then(Value::as_str) {
            // An agent can repeat the exact same standard receipt in a
            // notification immediately after replying to set_config_option.
            Some("config_option_update") => {
                if matches!((sid, receipt(update)), (Some(id), Some((model, "false"))) if self.is_standard(id, model))
                {
                    return;
                }
                self.invalidate(sid);
            }
            Some("current_model_update") => self.invalidate(sid),
            _ => {}
        }
    }

    pub(super) fn observe_config(&self, sid: &str, result: &Value) {
        self.note_option(&result["configOptions"]);
        self.invalidate(Some(sid));
        if let Some((model, "false")) = receipt(result) {
            *self.standard.lock() = Some((sid.into(), model.into()));
        }
    }

    pub(super) fn observe_model(&self, sid: &str, model: &str, result: &Value) {
        self.invalidate(Some(sid));
        if !accepted(result) {
            return;
        }
        let state = &result["_meta"]["modelState"];
        let Some(row) = state["availableModels"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["modelId"] == model))
        else {
            return;
        };
        let options = &row["_meta"]["modelOptions"];
        self.note_option(options);
        if state["currentModelId"] == model
            && supports_fast_model(row)
            && option(options, "fast").is_some_and(|fast| fast["currentValue"] == "false")
        {
            *self.standard.lock() = Some((sid.into(), model.into()));
        }
    }
}

impl AcpClient {
    pub(crate) fn official_fast_model(&self, model: &str) -> bool {
        !self.is_custom_route()
            && crate::providers::is_session_provider_official(self.route_provider_id())
            && self
                .fast
                .models
                .get()
                .is_some_and(|models| models.contains(model))
    }

    /// Older mirrors, automations and the local session API omit the choice.
    /// Only an official model on this process can need a sticky Fast reset.
    pub(crate) fn implicit_standard_mode(&self, model: &str) -> Option<FastMode> {
        self.official_fast_model(model).then(|| FastMode {
            model_id: model.into(),
            enabled: false,
        })
    }

    pub(crate) fn standard_confirmed(&self, sid: &str, model: &str) -> bool {
        self.official_fast_model(model) && self.fast.is_standard(sid, model)
    }

    pub(crate) async fn apply_fast_mode(&self, sid: &str, choice: &FastMode) -> Result<(), String> {
        let model = choice.model_id.as_str();
        if sid.trim().is_empty()
            || model.trim().is_empty()
            || model == "default"
            || self.is_custom_route()
            || !crate::providers::is_session_provider_official(self.route_provider_id())
        {
            return Err("FAST_MODE_NOT_APPLIED: an explicit official model is required".into());
        }
        let Some(models) = self.fast.models.get() else {
            return Err("FAST_MODE_NOT_APPLIED: missing agent capabilities".into());
        };
        if !models.contains(model) {
            // Legacy agents have no Fast at all. A stale GUI catalog must not
            // disable ordinary sends on those installations.
            if !choice.enabled && !self.fast.seen_fast.load(Ordering::Relaxed) {
                return Ok(());
            }
            return Err("FAST_MODE_NOT_APPLIED: model does not advertise Fast".into());
        }
        if !choice.enabled && self.standard_confirmed(sid, model) {
            return Ok(());
        }
        self.fast.invalidate(Some(sid));
        let value = if choice.enabled { "true" } else { "false" };
        let result = self
            .request_timeout(
                "session/set_config_option",
                json!({"sessionId":sid, "configId":"fast", "value":value}),
                5,
            )
            .await;
        // A concurrent set_model may have returned a pre-change snapshot while
        // this request was in flight. A lost reply leaves the speed unknown.
        self.fast.invalidate(Some(sid));
        let result = result.map_err(|_| "FAST_MODE_NOT_APPLIED: configuration request failed")?;
        if receipt(&result) != Some((model, value)) {
            return Err("FAST_MODE_NOT_APPLIED: model or speed was not confirmed".into());
        }
        self.fast.observe_config(sid, &result);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, BufReader};

    fn row() -> Value {
        json!({"modelId":"m","_meta":{"modelOptions":[
            {"id":"fast","kind":"boolean","values":[{"value":"false"},{"value":"true"}],"currentValue":"false"}
        ]}})
    }
    fn choice(enabled: bool) -> FastMode {
        FastMode {
            model_id: "m".into(),
            enabled,
        }
    }
    fn state(model: Value) -> Value {
        json!({"_meta":{"modelState":{"currentModelId":"m","availableModels":[model]}}})
    }
    fn echo(model: &str, value: Value) -> Value {
        json!({"configOptions":[{"id":"model","currentValue":model},{"id":"fast","currentValue":value}]})
    }

    impl AcpClient {
        /// In-memory peer for the session manager's send and stop tests.
        pub(crate) async fn fast_test_peer(
            expected: &'static [bool],
        ) -> (Arc<Self>, impl std::future::Future<Output = ()>) {
            let client = Self::test_stub(true);
            client.fast.initialize(&state(row()));
            let (writer, reader) = tokio::io::duplex(4096);
            *client.stdin.lock().await = Some(Box::new(writer));
            let peer = Arc::clone(&client);
            (client, async move {
                let mut lines = BufReader::new(reader).lines();
                for enabled in expected {
                    let line =
                        tokio::time::timeout(std::time::Duration::from_secs(2), lines.next_line())
                            .await
                            .unwrap()
                            .unwrap()
                            .unwrap();
                    let wire: Value = serde_json::from_str(&line).unwrap();
                    let value = enabled.to_string();
                    assert_eq!(wire["method"], "session/set_config_option");
                    assert_eq!(
                        wire["params"],
                        json!({"sessionId":"agent","configId":"fast","value":value})
                    );
                    Arc::clone(&peer)
                        .handle_line(
                            &json!({"id":wire["id"], "result": echo("m", json!(value))})
                                .to_string(),
                        )
                        .await;
                }
            })
        }
    }

    #[test]
    fn fast_requires_both_wire_values_and_a_visible_model() {
        assert!(supports_fast_model(&row()));
        for (field, bad) in [
            ("/modelId", json!("default")),
            ("/_meta/modelOptions/0/id", json!("speed")),
            ("/_meta/modelOptions/0/kind", json!("select")),
            ("/_meta/modelOptions/0/values/0/value", json!(false)),
            ("/_meta/modelOptions/0/values/1/value", json!(true)),
        ] {
            let mut model = row();
            *model.pointer_mut(field).unwrap() = bad;
            assert!(!supports_fast_model(&model), "{field}");
        }
        let mut hidden = row();
        hidden["_meta"]["hidden"] = json!(true);
        assert!(!supports_fast_model(&hidden));
    }

    #[tokio::test]
    async fn fast_rejects_custom_routes_and_unadvertised_choices() {
        let legacy = AcpClient::test_stub(true);
        legacy.fast.initialize(&json!({}));
        assert!(legacy.implicit_standard_mode("m").is_none());
        legacy.apply_fast_mode("s", &choice(false)).await.unwrap();
        assert!(legacy.apply_fast_mode("s", &choice(true)).await.is_err());
        legacy.fast.observe_config("s", &echo("m", json!("true")));
        assert!(legacy.apply_fast_mode("s", &choice(false)).await.is_err());
        let mut client = AcpClient::test_stub(true);
        Arc::get_mut(&mut client).unwrap().custom_route = true;
        client.fast.initialize(&state(row()));
        assert!(client.implicit_standard_mode("m").is_none());
        assert!(client.apply_fast_mode("s", &choice(true)).await.is_err());
        assert_eq!(client.next_id.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn fast_standard_receipts_stay_on_their_own_session_and_model() {
        let client = AcpClient::test_stub(true);
        let catalog = state(row());
        client.fast.initialize(&catalog);
        assert!(client.implicit_standard_mode("default").is_none());
        assert!(client.implicit_standard_mode("other").is_none());
        // Global model defaults do not prove a resumed chat is standard.
        assert!(client.apply_fast_mode("s", &choice(false)).await.is_err());
        client.fast.observe_model("s", "m", &catalog);
        client.apply_fast_mode("s", &choice(false)).await.unwrap();
        let mut refused = catalog.clone();
        refused["success"] = json!(false);
        client.fast.observe_model("s", "m", &refused);
        assert!(!client.standard_confirmed("s", "m"));
        client.fast.observe_model("s", "m", &catalog);
        assert!(client
            .apply_fast_mode("other", &choice(false))
            .await
            .is_err());
        client.fast.observe_config("s", &echo("m", json!("true")));
        assert!(client.apply_fast_mode("s", &choice(false)).await.is_err());
        client
            .fast
            .observe_config("s", &echo("other", json!("false")));
        assert!(client.apply_fast_mode("s", &choice(false)).await.is_err());
        client.fast.observe_config("s", &echo("m", json!("false")));
        client.apply_fast_mode("s", &choice(false)).await.unwrap();
        let mut update = echo("m", json!("false"));
        update["sessionUpdate"] = json!("config_option_update");
        client.fast.on_update(Some("s"), &update);
        assert!(client.standard_confirmed("s", "m"));
        update["configOptions"][1]["currentValue"] = json!("true");
        client.fast.on_update(Some("s"), &update);
        assert!(!client.standard_confirmed("s", "m"));
        client.fast.observe_config("s", &echo("m", json!("false")));
        client.fast.on_update(
            Some("s"),
            &json!({"update":{"sessionUpdate":"config_option_update"}}),
        );
        assert!(client.apply_fast_mode("s", &choice(false)).await.is_err());
    }

    #[tokio::test]
    async fn fast_wire_targets_explicit_agent_and_checks_both_echoes() {
        let client = AcpClient::test_stub(true);
        client.fast.initialize(&state(row()));
        *client.agent_session_id.lock() = Some("other".into());
        let (writer, reader) = tokio::io::duplex(4096);
        *client.stdin.lock().await = Some(Box::new(writer));
        let mut lines = BufReader::new(reader).lines();
        let mut refusal = echo("m", json!("true"));
        refusal["success"] = json!(false);
        let mut ambiguous = echo("m", json!("true"));
        ambiguous["configOptions"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"fast","currentValue":"false"}));
        for (enabled, reply, accepted) in [
            (true, echo("m", json!("true")), true),
            (false, echo("m", json!("true")), false),
            (false, echo("other", json!("false")), false),
            (false, echo("m", json!(false)), false),
            (true, refusal, false),
            (true, ambiguous, false),
            (
                true,
                json!({"configOptions":[{"id":"fast","currentValue":"true"}]}),
                false,
            ),
            (true, json!({}), false),
            (false, echo("m", json!("false")), true),
        ] {
            let target = Arc::clone(&client);
            let send =
                tokio::spawn(async move { target.apply_fast_mode("s", &choice(enabled)).await });
            let line = tokio::time::timeout(std::time::Duration::from_secs(2), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let wire: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(wire["method"], "session/set_config_option");
            assert_eq!(
                wire["params"],
                json!({"sessionId":"s","configId":"fast","value":enabled.to_string()})
            );
            Arc::clone(&client)
                .handle_line(&json!({"id":wire["id"],"result":reply}).to_string())
                .await;
            let result = send.await.unwrap();
            assert_eq!(result.is_ok(), accepted);
            if !accepted {
                assert!(result.unwrap_err().starts_with("FAST_MODE_NOT_APPLIED"));
            }
        }
        assert!(client.pending.lock().is_empty());
        let before = client.next_id.load(Ordering::SeqCst);
        client.apply_fast_mode("s", &choice(false)).await.unwrap();
        assert_eq!(client.next_id.load(Ordering::SeqCst), before);
    }

    /// No session/prompt. Only switch the speed of a disposable, empty session.
    #[tokio::test]
    #[ignore = "requires signed-in Grok Build with grok-4.7 Fast and an isolated GROK_APP_HOME"]
    async fn installed_unified_fast_options() {
        let home =
            std::path::PathBuf::from(std::env::var_os("GROK_APP_HOME").expect("isolated home"));
        let cwd = home.join("empty-fast-project");
        std::fs::create_dir_all(&cwd).unwrap();
        let model = "grok-4.7";
        let (client, _events) = AcpClient::spawn_with_home(
            which::which("grok").unwrap(),
            cwd,
            "shared",
            crate::acp_client::SpawnOptions {
                model_id: Some(model.into()),
                route_provider_id: Some(crate::providers::SESSION_PROVIDER_OFFICIAL.into()),
                empty_mcp_servers: true,
                use_app_director_rules: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let result: Result<(), String> = async {
            let sid = client
                .initialize_and_new_session()
                .await
                .map_err(|e| e.message)?;
            client.set_model_for(&sid, model).await?;
            for enabled in [true, false] {
                client
                    .apply_fast_mode(
                        &sid,
                        &FastMode {
                            model_id: model.into(),
                            enabled,
                        },
                    )
                    .await?;
            }
            Ok(())
        }
        .await;
        client.kill().await;
        result.unwrap();
    }
}
