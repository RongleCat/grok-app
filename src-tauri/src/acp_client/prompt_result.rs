//! Deliver each successful prompt once, in the same queue as its stream.
//! A host turn id also distinguishes stop → resend on the same ACP session.
use super::{AcpClient, AcpEvent, Pending};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Debug, Clone)]
pub struct PromptTurn {
    pub(crate) app_session_id: String,
    pub(crate) id: String,
    handled: Arc<Notify>,
}

impl PromptTurn {
    pub(crate) fn new(app_session_id: &str, id: &str) -> Self {
        Self {
            app_session_id: app_session_id.into(),
            id: id.into(),
            handled: Arc::new(Notify::new()),
        }
    }

    pub(crate) fn owns(&self, active: Option<&str>) -> bool {
        active == Some(self.id.as_str())
    }

    pub(crate) fn dispatched(&self) {
        self.handled.notify_one();
    }

    pub(super) async fn wait_for_dispatch(&self) {
        // If the pump was lost, retain the manager's bounded recovery (#522).
        if tokio::time::timeout(Duration::from_secs(5), self.handled.notified())
            .await
            .is_err()
        {
            tracing::warn!(turn = %self.id, "prompt event dispatch stalled");
        }
    }
}

/// Most fallbacks never get another response. Bound their memory per
/// transport and retain only routing data, never prompt bodies or waiters.
#[derive(Default)]
pub(super) struct FallbackPrompts(VecDeque<(u64, String, PromptTurn)>);

impl FallbackPrompts {
    const LIMIT: usize = 1024;

    pub(super) fn remember(&mut self, id: u64, sid: &str, turn: &PromptTurn) {
        if self.0.len() == Self::LIMIT {
            self.0.pop_front();
        }
        self.0.push_back((id, sid.into(), turn.clone()));
    }

    pub(super) fn take(&mut self, id: u64) -> Option<(String, PromptTurn)> {
        let index = self.0.iter().position(|entry| entry.0 == id)?;
        self.0.remove(index).map(|(_, sid, turn)| (sid, turn))
    }
}

impl AcpClient {
    /// Both real results and the quiet-window fallback own the removed waiter.
    /// Queue usage first, since completion can immediately park a background chat.
    pub(super) fn resolve_result(&self, p: Pending, result: Value) {
        if p.method == "session/prompt" {
            // session/prompt result.usage is a **billing aggregate** for the
            // turn (often summed across modelCalls). Frontend must NOT use it
            // as context-window occupancy — that lives on stream
            // params._meta.totalTokens (source: context_size).
            if let Some(usage) = result
                .get("usage")
                .or_else(|| result.pointer("/_meta/usage"))
            {
                let u64_field = |camel: &str, snake: &str| {
                    usage
                        .get(camel)
                        .or_else(|| usage.get(snake))
                        .and_then(|v| v.as_u64())
                        .filter(|n| *n > 0)
                };
                let _ = self.event_tx.send((
                    p.session_id.clone(),
                    AcpEvent::UsageReported {
                        total_tokens: u64_field("totalTokens", "total_tokens"),
                        input_tokens: u64_field("inputTokens", "input_tokens"),
                        output_tokens: u64_field("outputTokens", "output_tokens"),
                        system_tokens: None,
                        tools_tokens: None,
                        history_tokens: None,
                        cached_read_tokens: u64_field(
                            "cachedReadTokens",
                            "cache_read_input_tokens",
                        ),
                        cache_creation_tokens: u64_field(
                            "cacheCreationTokens",
                            "cache_creation_input_tokens",
                        ),
                        reasoning_tokens: u64_field("reasoningTokens", "reasoning_tokens"),
                        cost_usd_ticks: u64_field("costUsdTicks", "cost_usd_ticks"),
                        model_calls: u64_field("modelCalls", "model_calls"),
                        api_duration_ms: u64_field("apiDurationMs", "api_duration_ms"),
                        cost_is_partial: usage
                            .get("costIsPartial")
                            .or_else(|| usage.get("cost_is_partial"))
                            .and_then(|v| v.as_bool()),
                        usage_is_incomplete: usage
                            .get("usageIsIncomplete")
                            .or_else(|| usage.get("usage_is_incomplete"))
                            .and_then(|v| v.as_bool()),
                        context_window: None,
                        percentage: None,
                        // Distinct from sessionUpdate `turn_completed` so
                        // the UI does not double-count the same turn.
                        source: "prompt_result".to_string(),
                    },
                ));
            }

            let stop_reason = result
                .get("stopReason")
                .or_else(|| result.get("stop_reason"))
                .and_then(Value::as_str)
                .unwrap_or("end_turn")
                .to_owned();
            let _ = self.event_tx.send((
                p.session_id,
                AcpEvent::PromptComplete {
                    turn: p.turn,
                    stop_reason,
                    authoritative: true,
                },
            ));
        }
        let _ = p.tx.send(Ok(result));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::sync::{mpsc, oneshot};

    fn client_with_events() -> (
        Arc<AcpClient>,
        mpsc::UnboundedReceiver<(Option<String>, AcpEvent)>,
    ) {
        let mut client = AcpClient::test_stub(true);
        let (tx, rx) = mpsc::unbounded_channel();
        Arc::get_mut(&mut client).unwrap().event_tx = tx;
        (client, rx)
    }

    #[tokio::test]
    async fn prompt_waiter_never_overtakes_its_usage_or_terminal_event() {
        let (client, mut events) = client_with_events();
        let (writer, reader) = tokio::io::duplex(4096);
        *client.stdin.lock().await = Some(Box::new(writer));
        let worker = client.clone();
        let wait = tokio::spawn(async move {
            worker
                .prompt_for(
                    "agent-a",
                    "message",
                    Some(PromptTurn::new("chat-a", "turn-a")),
                )
                .await
        });
        let line = BufReader::new(reader)
            .lines()
            .next_line()
            .await
            .unwrap()
            .unwrap();
        let id = serde_json::from_str::<Value>(&line).unwrap()["id"].clone();
        let reply = json!({"id":id,"result":{"usage":{"totalTokens":7}}}).to_string();
        client.clone().handle_line(&reply).await;
        let (sid, usage) = events.try_recv().unwrap();
        assert_eq!(sid.as_deref(), Some("agent-a"));
        assert!(matches!(
            usage,
            AcpEvent::UsageReported {
                total_tokens: Some(7),
                ..
            }
        ));
        let (sid, done) = events.try_recv().unwrap();
        assert_eq!(sid.as_deref(), Some("agent-a"));
        let AcpEvent::PromptComplete {
            authoritative: true,
            turn: Some(receipt),
            stop_reason,
        } = done
        else {
            panic!("missing prompt completion")
        };
        assert_eq!(stop_reason, "end_turn");
        assert!(receipt.owns(Some("turn-a")));
        assert!(!receipt.owns(Some("turn-b")));
        tokio::task::yield_now().await;
        assert!(!wait.is_finished());
        receipt.dispatched();
        tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        client.handle_line(&reply).await;
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn quiet_fallback_owns_only_its_turn_and_ignores_late_success() {
        let (client, mut events) = client_with_events();
        let mut receivers = Vec::new();
        for (id, sid) in [(1, "a"), (2, "b")] {
            let (tx, rx) = oneshot::channel();
            receivers.push(rx);
            client.pending.lock().insert(
                id,
                Pending {
                    method: "session/prompt".into(),
                    session_id: Some(sid.into()),
                    turn: Some(PromptTurn::new("chat", sid)),
                    tx,
                },
            );
        }
        client.complete_pending_prompt_fallback(&[1], "cancelled");
        let (sid, done) = events.try_recv().unwrap();
        assert_eq!(sid.as_deref(), Some("a"));
        assert!(
            matches!(done,AcpEvent::PromptComplete{authoritative:true,turn:Some(_),stop_reason} if stop_reason=="cancelled")
        );
        assert!(receivers[0].try_recv().unwrap().is_ok());
        client
            .clone()
            .handle_line(r#"{"id":1,"result":{"stopReason":"end_turn","usage":{"totalTokens":1}}}"#)
            .await;
        assert!(events.try_recv().is_err());
        assert!(receivers[1].try_recv().is_err());
        assert!(client.pending.lock().contains_key(&2));
        // The authoritative success consumed the receipt. A duplicate error
        // or a response for any unrelated / cancelled request cannot fail B.
        for id in [1, 99] {
            client
                .clone()
                .handle_line(&json!({"id":id,"error":{"message":"stale"}}).to_string())
                .await;
        }
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn fallback_receipts_are_bounded_and_consumed_once() {
        let mut receipts = FallbackPrompts::default();
        let last = FallbackPrompts::LIMIT as u64;
        for id in 0..=last {
            receipts.remember(id, "agent", &PromptTurn::new("chat", &id.to_string()));
        }
        assert!(receipts.take(0).is_none());
        assert!(receipts.take(1).unwrap().1.owns(Some("1")));
        assert!(receipts.take(1).is_none());
        assert!(receipts.take(last).is_some());
    }

    #[tokio::test]
    async fn late_error_after_quiet_fallback_keeps_original_owner() {
        let (client, mut events) = client_with_events();
        for (id, agent, turn) in [(1, "a", "first"), (2, "b", "second")] {
            let (tx, _rx) = oneshot::channel();
            client.pending.lock().insert(
                id,
                Pending {
                    method: "session/prompt".into(),
                    session_id: Some(agent.into()),
                    turn: Some(PromptTurn::new(&format!("chat-{agent}"), turn)),
                    tx,
                },
            );
            if id == 1 {
                client.complete_pending_prompt_fallback(&[id], "end_turn");
                assert!(matches!(
                    events.try_recv().unwrap().1,
                    AcpEvent::PromptComplete { .. }
                ));
            }
        }
        let late = r#"{"id":1,"error":{"code":-32000,"message":"provider failed"}}"#;
        client.clone().handle_line(late).await;
        let (sid, error) = events.try_recv().unwrap();
        let AcpEvent::Error { turn, error } = error else {
            panic!("late failure lost");
        };
        assert_eq!(turn.app_session_id, "chat-a");
        assert!(turn.owns(Some("first")));
        assert!(error.message.contains("provider failed"));
        assert_eq!(sid.as_deref(), Some("a"));
        assert!(client.pending.lock().contains_key(&2));
        client.handle_line(late).await;
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn reverse_requests_are_scoped_to_the_wire_owner() {
        let (client, mut events) = client_with_events();
        for (id, method) in [
            "session/request_permission",
            "_x.ai/exit_plan_mode",
            "_x.ai/ask_user_question",
        ]
        .iter()
        .enumerate()
        {
            client.clone().handle_line(&json!({"id":id,"method":method,"params":{
                "sessionId":"other","toolCall":{"toolCallId":"demo","title":"check"},"questions":[{"question":"ok?"}]
            }}).to_string()).await;
            assert_eq!(events.try_recv().unwrap().0.as_deref(), Some("other"));
        }
    }
}
