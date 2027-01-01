//! One isolated ACP exchange. The RPC and event stream have separate
//! completion signals: an RPC error need not enqueue any event.

use super::{clip_detail, OfficialAcpProgress, OfficialProgressCb, OFFICIAL_CATALOG_MODEL};
use crate::acp_client::{AcpClient, AcpEvent, PermissionOutcome};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

type Events = mpsc::UnboundedReceiver<(Option<String>, AcpEvent)>;

enum Failure {
    Setup(String),
    Prompt(String),
}

pub(super) async fn run(
    client: &Arc<AcpClient>,
    events: Events,
    prompt: &str,
    budget: Duration,
    progress: Option<&OfficialProgressCb>,
) -> Result<String, String> {
    let request = async {
        // Opening a session and applying the model consume the same budget
        // as the prompt. Collect still owns cleanup if spawn used it all.
        let started = tokio::time::Instant::now();
        let remaining = || budget.saturating_sub(started.elapsed());
        if budget.is_zero() {
            return Err(Failure::Setup("official ACP timeout".into()));
        }
        let (sid, _) = timeout(
            remaining().min(Duration::from_secs(45)),
            client.initialize_and_open_session(None, false),
        )
        .await
        .map_err(|_| Failure::Setup("official ACP open timeout".into()))?
        .map_err(|e| Failure::Setup(format!("official ACP open: {}", e.message)))?;
        if client.needs_session_effort(OFFICIAL_CATALOG_MODEL)
            && !matches!(
                timeout(
                    remaining().min(Duration::from_secs(5)),
                    client.set_model_for(&sid, OFFICIAL_CATALOG_MODEL)
                )
                .await,
                Ok(Ok(()))
            )
        {
            return Err(Failure::Setup(
                "official ACP could not apply reasoning effort".into(),
            ));
        }
        if let Some(cb) = progress {
            cb(OfficialAcpProgress {
                detail: "connected…".into(),
                tool_title: None,
                tool_status: Some("in_progress".into()),
            });
        }
        let left = remaining();
        if left.is_zero() {
            return Err(Failure::Setup("official ACP timeout".into()));
        }
        match timeout(left, client.prompt(prompt)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(Failure::Prompt(format!(
                "official ACP prompt: {}",
                e.message
            ))),
            Err(_) => {
                client.abort_pending_prompts("official aux timeout");
                // A stalled peer may have stopped reading stdin as well.
                let _ = timeout(Duration::from_secs(1), client.cancel()).await;
                Err(Failure::Prompt("official ACP timeout".into()))
            }
        }
    };
    collect(client, events, request, progress).await
}

async fn collect(
    client: &Arc<AcpClient>,
    mut events: Events,
    request: impl Future<Output = Result<(), Failure>>,
    progress: Option<&OfficialProgressCb>,
) -> Result<String, String> {
    // The transport reader holds its own Arc. Dropping the request alone
    // cannot close it. Dropping this sender on cancellation also triggers
    // cleanup, including if the caller goes away during shutdown.
    let (finish, stop) = oneshot::channel::<()>();
    let owned = Arc::clone(client);
    let cleanup = tokio::spawn(async move {
        let _ = stop.await;
        if timeout(Duration::from_secs(10), owned.kill())
            .await
            .is_err()
        {
            tracing::warn!(target: "official_aux", "ACP shutdown timed out");
        }
    });

    let mut text = String::new();
    let (result, drain) = {
        let pump = async {
            while let Some((_, event)) = events.recv().await {
                if let AcpEvent::PermissionRequest { rpc_id, .. } = event {
                    let _ = client
                        .respond_permission(
                            rpc_id,
                            PermissionOutcome::Selected {
                                option_id: crate::permission::FALLBACK_ALLOW_ONCE.into(),
                            },
                        )
                        .await;
                } else if !observe(event, &mut text, progress) {
                    break;
                }
            }
        };
        // Keep the pump scoped to this future. A blocked permission write
        // must also be cancelled as soon as the RPC finishes.
        tokio::pin!(request);
        tokio::select! {
            biased;
            result = &mut request => (result, true),
            _ = pump => (request.await, false),
        }
    };
    events.close();
    let _ = finish.send(());
    if drain {
        // The RPC oneshot may wake before we consume final queued chunks.
        // Ignore pending permission requests once the exchange has ended.
        while let Some((_, event)) = events.recv().await {
            if !observe(event, &mut text, progress) {
                break;
            }
        }
    }
    if let Err(e) = cleanup.await {
        tracing::warn!(target: "official_aux", "ACP shutdown task failed: {e}");
    }
    match result {
        Err(Failure::Prompt(_)) if text.trim().len() > 40 => {
            tracing::warn!(target: "official_aux", "ACP prompt failed, retaining partial response");
            Ok(text)
        }
        Err(Failure::Setup(e) | Failure::Prompt(e)) => Err(e),
        Ok(()) if text.trim().is_empty() => Err("official ACP empty response".into()),
        Ok(()) => {
            tracing::info!(target: "official_aux", "ACP ok chars={}", text.len());
            Ok(text)
        }
    }
}

/// Returns false at the first terminal event, even while draining a backlog.
fn observe(event: AcpEvent, text: &mut String, progress: Option<&OfficialProgressCb>) -> bool {
    let (tool_title, status) = match event {
        AcpEvent::Stream { text: chunk, .. } if !chunk.is_empty() => {
            text.push_str(&chunk);
            (None, String::new())
        }
        AcpEvent::ToolCall {
            title,
            kind,
            status,
            ..
        } => {
            let label = if title.is_empty() {
                kind.replace('_', " ")
            } else {
                title
            };
            ((!label.is_empty()).then_some(label), status)
        }
        AcpEvent::PromptComplete {
            authoritative: true,
            ..
        }
        | AcpEvent::ProcessExited { .. }
        | AcpEvent::Error { .. } => return false,
        _ => return true,
    };
    if let Some(cb) = progress {
        let mut detail = clip_detail(text, 4_000);
        if detail.is_empty() {
            detail = tool_title.clone().unwrap_or_default();
        }
        cb(OfficialAcpProgress {
            detail,
            tool_title,
            tool_status: Some(if status.is_empty() {
                "in_progress".into()
            } else {
                status
            }),
        });
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_client::StreamKind;
    use std::future::{pending, ready};

    const LIMIT: Duration = Duration::from_secs(2);

    fn chunk(text: &str) -> (Option<String>, AcpEvent) {
        (
            None,
            AcpEvent::Stream {
                kind: StreamKind::Assistant,
                text: text.into(),
                message_id: None,
                done: false,
            },
        )
    }

    #[tokio::test]
    async fn an_expired_budget_skips_initialization_and_still_reaps_the_client() {
        let client = AcpClient::test_stub(true);
        let (tx, rx) = mpsc::unbounded_channel();
        let result = timeout(LIMIT, run(&client, rx, "unused", Duration::ZERO, None))
            .await
            .unwrap();
        assert_eq!(result.unwrap_err(), "official ACP timeout");
        assert!(tx.is_closed());
        assert!(!client.is_alive());
    }

    #[tokio::test]
    async fn setup_error_finishes_without_exit_event_or_sender_drop() {
        // The stub has no stdin: initialize fails without a transport exit.
        let client = AcpClient::test_stub(true);
        let (tx, rx) = mpsc::unbounded_channel();
        let result = timeout(LIMIT, run(&client, rx, "unused", LIMIT, None))
            .await
            .unwrap();
        assert!(result.unwrap_err().starts_with("official ACP open:"));
        assert!(tx.is_closed());
        assert!(!client.is_alive());
        assert_eq!(Arc::strong_count(&client), 1);
    }

    #[tokio::test]
    async fn prompt_failures_preserve_queued_text_without_waiting_for_a_terminal_event() {
        let body = "a partial response long enough to remain useful on failure";
        for (text, result) in [(body, Ok(body)), ("short", Err("prompt error"))] {
            let client = AcpClient::test_stub(true);
            let (tx, rx) = mpsc::unbounded_channel();
            tx.send(chunk(text)).unwrap();
            let failed = ready(Err(Failure::Prompt("prompt error".into())));
            let reply = timeout(LIMIT, collect(&client, rx, failed, None))
                .await
                .unwrap();
            assert_eq!(reply.as_deref().map_err(String::as_str), result);
            assert!(tx.is_closed());
            assert!(!client.is_alive());
        }
    }

    #[tokio::test]
    async fn success_drains_through_authoritative_completion_only() {
        let client = AcpClient::test_stub(true);
        let (tx, rx) = mpsc::unbounded_channel();
        for (text, authoritative) in [("start", false), (" end", true)] {
            tx.send(chunk(text)).unwrap();
            tx.send((
                None,
                AcpEvent::PromptComplete {
                    turn: None,
                    stop_reason: "end_turn".into(),
                    authoritative,
                },
            ))
            .unwrap();
        }
        tx.send(chunk("late")).unwrap();
        let result = timeout(LIMIT, collect(&client, rx, ready(Ok(())), None))
            .await
            .unwrap();
        assert_eq!(result.unwrap(), "start end");
        assert!(tx.is_closed());
        assert_eq!(Arc::strong_count(&client), 1);
    }

    #[tokio::test]
    async fn completed_rpc_without_events_does_not_detach_a_listener() {
        let client = AcpClient::test_stub(true);
        let (tx, rx) = mpsc::unbounded_channel();
        let result = timeout(LIMIT, collect(&client, rx, ready(Ok(())), None))
            .await
            .unwrap();
        assert_eq!(result.unwrap_err(), "official ACP empty response");
        assert!(tx.is_closed());
        assert_eq!(Arc::strong_count(&client), 1);
    }

    #[tokio::test]
    async fn dropping_inflight_request_closes_listener_and_stops_transport() {
        let client = AcpClient::test_stub(true);
        let (tx, rx) = mpsc::unbounded_channel();
        let seen = Arc::new(tokio::sync::Notify::new());
        let notify = Arc::clone(&seen);
        let cb: OfficialProgressCb = Arc::new(move |p| {
            assert_eq!(p.detail, "streaming");
            notify.notify_one();
        });
        let owned = Arc::clone(&client);
        let task = tokio::spawn(async move { collect(&owned, rx, pending(), Some(&cb)).await });
        tx.send(chunk("streaming")).unwrap();
        timeout(LIMIT, seen.notified()).await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(tx.is_closed());
        timeout(LIMIT, async {
            while client.is_alive() || Arc::strong_count(&client) != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}
