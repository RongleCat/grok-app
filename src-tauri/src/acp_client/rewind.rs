//! A successful JSON-RPC envelope can still describe a declined rewind.
//! Grok Build 2.0.25 returns success=false, error=null without changing the
//! live conversation or its persisted history.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RewindOutcome {
    Applied,
    NeedsFreshSession,
}

impl RewindOutcome {
    pub(super) fn decode(value: &Value, index: u32, files: bool) -> Result<Self, String> {
        let target = value
            .get("target_prompt_index")
            .or_else(|| value.get("targetPromptIndex"));
        let mode = value.get("mode").and_then(Value::as_str);
        if let Some(error) = value.get("error").filter(|e| !e.is_null() && *e != "") {
            // A second cut after a local rebuild can target history present
            // only in the host journal. 2.0.25 explicitly reports a missing
            // point without touching the agent. Never try a nearby index.
            if value["success"] == false
                && target.and_then(Value::as_u64) == Some(u64::from(index))
                && mode == Some("conversation_only")
                && ["reverted_files", "conflicts"]
                    .iter()
                    .all(|key| value[*key].as_array().is_some_and(Vec::is_empty))
                && error == &format!("Cannot rewind to prompt #{index}: it is not a rewind point")
            {
                return if files {
                    Err("agent did not restore files".into())
                } else {
                    Ok(Self::NeedsFreshSession)
                };
            }
            return Err(format!(
                "agent rewind failed: {}",
                super::session_info_error_text(error)
            ));
        }
        if target.is_some_and(|t| t.as_u64() != Some(u64::from(index))) {
            return Err("agent rewound to a different prompt".into());
        }
        if files && matches!(mode, Some("conversation_only" | "conversationOnly")) {
            return Err("agent did not restore files".into());
        }
        match value.get("success").or_else(|| value.get("ok")) {
            Some(Value::Bool(false)) if !files && mode == Some("conversation_only") => {
                Ok(Self::NeedsFreshSession)
            }
            Some(Value::Bool(true)) => Ok(Self::Applied),
            // Older agents acknowledge a completed request with null or {}.
            None if value.is_null() || value.is_object() => Ok(Self::Applied),
            _ => Err("agent declined rewind".into()),
        }
    }

    pub(crate) fn require_native(self) -> Result<(), String> {
        match self {
            Self::Applied => Ok(()),
            Self::NeedsFreshSession => Err("agent did not truncate the conversation".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn missing_point_after_an_earlier_rebuild_can_only_cut_the_journal() {
        let result = json!({
            "success": false, "target_prompt_index": 998, "mode": "conversation_only",
            "reverted_files": [], "clean_files": [], "conflicts": [], "prompt_text": null,
            "error": "Cannot rewind to prompt #998: it is not a rewind point"
        });
        let cut = RewindOutcome::decode(&result, 998, false).unwrap();
        assert_eq!(cut, RewindOutcome::NeedsFreshSession);
        assert!(cut.require_native().is_err());
        assert_eq!(
            RewindOutcome::decode(&result, 998, true).unwrap_err(),
            "agent did not restore files"
        );
        assert!(RewindOutcome::decode(&result, 999, false).is_err());
        for (key, replacement) in [
            (
                "error",
                json!("Cannot rewind to prompt #997: it is not a rewind point"),
            ),
            ("error", json!("permission denied")),
            ("conflicts", json!(["a"])),
            ("reverted_files", json!(["a"])),
            ("success", json!(true)),
            ("mode", json!("files")),
        ] {
            let mut other = result.clone();
            other[key] = replacement;
            assert!(RewindOutcome::decode(&other, 998, false).is_err());
        }
    }

    #[test]
    fn unified_no_op_requires_a_clean_conversation_and_cannot_keep_a_fork() {
        let result = json!({"success":false, "error":null, "target_prompt_index":0, "mode":"conversation_only"});
        let outcome = RewindOutcome::decode(&result, 0, false).unwrap();
        assert_eq!(outcome, RewindOutcome::NeedsFreshSession);
        assert!(outcome.require_native().is_err());
        assert!(RewindOutcome::decode(&result, 0, true).is_err());
        assert!(RewindOutcome::decode(
            &json!({"success":true, "mode":"conversation_only"}),
            0,
            true
        )
        .is_err());
    }

    #[test]
    fn a_refusal_error_or_different_target_must_never_be_reported_as_success() {
        for result in [
            json!({"success":false}),
            json!({"ok":false}),
            json!(false),
            json!({"success":true, "error":{"message":"rejected"}}),
            json!({"success":true, "targetPromptIndex":2}),
        ] {
            assert!(RewindOutcome::decode(&result, 1, false).is_err());
        }
        for result in [
            Value::Null,
            json!({}),
            json!({"success":true, "target_prompt_index":1}),
        ] {
            assert_eq!(
                RewindOutcome::decode(&result, 1, false),
                Ok(RewindOutcome::Applied)
            );
        }
    }
}
