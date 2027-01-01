//! Grok Build 2.x sends full JS workflow revisions without creating state.json.
//! Project fields before broadcast. Objectives, results, prompts and event
//! details never cross IPC or enter the transcript through this path.
use super::{
    agent_id_ok, agent_is_open, one_line, opt_u64, run_is_open, WorkflowAgentDto, WorkflowPhaseDto,
    WorkflowRunDto, MAX_AGENT_PROBES,
};
use serde_json::{json, Value};
use std::collections::HashSet;

fn id(item: &Value, key: &str) -> Option<String> {
    let text = item.get(key)?.as_str()?.trim();
    (text.len() <= 128 && agent_id_ok(text)).then(|| text.to_string())
}

fn label(item: &Value, key: &str) -> Option<String> {
    let text = one_line(item.get(key)?.as_str()?, 160);
    (!text.is_empty()).then_some(text)
}

pub(crate) fn live_update(update: &Value) -> Option<Value> {
    let run_id = id(update, "run_id")?;
    let revision = opt_u64(update, "revision")?;
    let name = label(update, "name")?;
    let status = label(update, "status")?;
    let running = run_is_open(&status);
    let phases = update
        .get("phases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(128)
        .filter_map(|phase| {
            Some(WorkflowPhaseDto {
                title: label(phase, "title")?,
                state: label(phase, "state"),
                detail: None,
            })
        })
        .collect();
    let mut seen = HashSet::new();
    let agents = update
        .get("agents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(MAX_AGENT_PROBES)
        .filter_map(|agent| {
            let agent_id = id(agent, "agent_id")?;
            if !seen.insert(agent_id.clone()) {
                return None;
            }
            let state = label(agent, "state").unwrap_or_default();
            Some(WorkflowAgentDto {
                label: label(agent, "label").unwrap_or_else(|| agent_id.clone()),
                agent_id,
                phase: label(agent, "phase"),
                running: running && agent_is_open(&state),
                state,
                model: label(agent, "model")
                    .or_else(|| label(agent, "model_id"))
                    .or_else(|| label(agent, "effective_model_id")),
                tokens_used: opt_u64(agent, "tokens_used"),
                duration_ms: opt_u64(agent, "duration_ms"),
                started_at_ms: None,
            })
        })
        .collect();
    let run = WorkflowRunDto {
        run_id,
        name,
        running,
        status,
        current_phase: label(update, "current_phase"),
        agent_budget: opt_u64(update, "agent_budget"),
        agents_used: opt_u64(update, "agents_used"),
        elapsed_ms: opt_u64(update, "elapsed_ms"),
        objective: None,
        phases,
        agents,
    };
    Some(json!({ "revision": revision, "run": run }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_client::{adopt_session_update, AcpEvent};

    #[test]
    fn js_workflow_update_is_stamped_ephemeral_fleet_data() {
        let mut params = json!({
            "sessionId": "parent",
            "update": {
                "sessionUpdate": "workflow_updated", "run_id":"wf_01a2", "revision":13,
                "status":"complete", "name":"local-check", "foreground":false,
                "objective":"PRIVATE", "last_event_detail":"PRIVATE", "result_summary":"PRIVATE",
                "phases":[{"title":"Inspect","state":"done","detail":"PRIVATE"}],
                "current_phase":"Inspect", "agents_used":1, "elapsed_ms":270,
                "agents":[{"agent_id":"child-1", "label":"reader", "phase":"Inspect",
                    "state":"completed", "tokens_used":0, "duration_ms":132, "prompt":"PRIVATE"}]
            }
        });
        let events = adopt_session_update(&params, false, Some("parent"));
        let [AcpEvent::FleetUpdate { kind, body }] = events.as_slice() else {
            panic!("expected just the workflow snapshot");
        };
        assert_eq!(kind, "workflow_updated");
        assert!(!body.to_string().contains("PRIVATE"));
        assert_eq!(body["revision"], 13);
        let run = &body["run"];
        assert_eq!(run["runId"], "wf_01a2");
        assert_eq!(run["elapsedMs"], 270);
        assert_eq!(run["currentPhase"], "Inspect");
        assert_eq!(run["phases"][0]["state"], "done");
        assert_eq!(run["agents"][0]["durationMs"], 132);
        assert_eq!(run["agents"][0]["tokensUsed"], 0);
        assert_eq!(run["running"], false);
        assert!(adopt_session_update(&params, true, Some("parent")).is_empty());
        params["sessionId"] = Value::Null;
        assert!(adopt_session_update(&params, false, None).is_empty());
    }

    #[test]
    fn bounds_live_lists_and_labels_without_truncating_ids() {
        let agents: Vec<_> = (0..256)
            .map(|i| json!({"agent_id":format!("agent-{i}"),"state":"running"}))
            .collect();
        let mut wire = json!({
            "run_id":"wf_1","revision":0,"name":"测".repeat(1000),
            "status":"active","agents":agents,"phases":vec![json!({"title":"A"}); 256]
        });
        let body = live_update(&wire).unwrap();
        let run = &body["run"];
        assert_eq!(run["running"], true);
        assert_eq!(run["name"].as_str().unwrap().chars().count(), 160);
        assert_eq!(run["agents"].as_array().unwrap().len(), 128);
        assert_eq!(run["phases"].as_array().unwrap().len(), 128);
        assert_eq!(run["agents"][0]["running"], true);
        wire["run_id"] = json!("a".repeat(129));
        assert!(live_update(&wire).is_none());
        wire["run_id"] = json!("wf_1");
        wire["revision"] = json!(-1);
        assert!(live_update(&wire).is_none());
    }
}
