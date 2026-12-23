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
        if let Some(error) = value.get("error").filter(|e| !e.is_null() && *e != "") {
            return Err(format!(
                "agent rewind failed: {}",
                super::session_info_error_text(error)
            ));
        }
        let target = value
            .get("target_prompt_index")
            .or_else(|| value.get("targetPromptIndex"));
        if target.is_some_and(|t| t.as_u64() != Some(u64::from(index))) {
            return Err("agent rewound to a different prompt".into());
        }
        let mode = value.get("mode").and_then(Value::as_str);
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
