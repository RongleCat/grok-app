//! A cancellable, chat-scoped preflight. No turn or user journal row exists
//! until the transport confirms the requested speed on the selected model.
use super::{LiveSession, SessionManager, SessionState};
use crate::acp_client::{AcpClient, FastMode};
use std::sync::Arc;

const CHANGED: &str = "FAST_MODE_NOT_APPLIED: session, process or model changed";

pub(super) struct FastSend<'a> {
    manager: &'a SessionManager,
    app_sid: &'a str,
    choice: FastMode,
    binding: Option<(Arc<AcpClient>, String)>,
}

impl SessionManager {
    /// Resolve an omitted choice only after focus/unpark and the per-chat send
    /// lock. A preceding send may just have enabled Fast, even if it stopped.
    pub(super) fn reserve_implicit_standard<'a>(
        &'a self,
        app_sid: &'a str,
    ) -> Result<Option<FastSend<'a>>, String> {
        let choice = self.with_session_mut(app_sid, |s| {
            if s.meta
                .provider_id
                .as_deref()
                .is_some_and(|id| !crate::providers::is_session_provider_official(id))
            {
                return None;
            }
            let model = s.model_id.as_deref().or(s.meta.model_id.as_deref())?;
            s.acp.as_ref()?.implicit_standard_mode(model)
        });
        choice
            .flatten()
            .map(|mode| self.reserve_fast_send(Some(app_sid), mode))
            .transpose()
    }

    pub(super) fn reserve_fast_send<'a>(
        &'a self,
        target: Option<&'a str>,
        choice: FastMode,
    ) -> Result<FastSend<'a>, String> {
        let app_sid = target
            .filter(|id| !id.trim().is_empty())
            .ok_or("FAST_MODE_NOT_APPLIED: explicit session required")?;
        let mut pending = self.pending_fast_sends.lock();
        if pending.contains_key(app_sid) {
            return Err("FAST_MODE_NOT_APPLIED: another send is checking this session".into());
        }
        pending.insert(app_sid.into(), false);
        Ok(FastSend {
            manager: self,
            app_sid,
            choice,
            binding: None,
        })
    }

    pub(super) fn cancel_fast_send(&self, app_sid: &str) {
        if let Some(cancelled) = self.pending_fast_sends.lock().get_mut(app_sid) {
            *cancelled = true;
        }
    }
}

impl FastSend<'_> {
    fn check_stop(&self) -> Result<(), String> {
        if self.manager.pending_fast_sends.lock().get(self.app_sid) != Some(&false) {
            return Err("TURN_CANCELLED: FAST_MODE_NOT_APPLIED".into());
        }
        Ok(())
    }

    fn target(&self, s: &LiveSession) -> Result<(Arc<AcpClient>, String), String> {
        self.check_stop()?;
        // An alive process without a route after rewind still needs the
        // normal CONNECT_FAILED reconnect path before any speed RPC (#1407).
        let binding = SessionManager::prompt_binding(s)?;
        if s.app_session_id != self.app_sid
            || s.fsm.state() != SessionState::Ready
            || SessionManager::live_session_is_busy(s)
            || s.model_id.as_deref().or(s.meta.model_id.as_deref()) != Some(&self.choice.model_id)
            || s.meta
                .provider_id
                .as_deref()
                .is_some_and(|id| !crate::providers::is_session_provider_official(id))
        {
            return Err(CHANGED.into());
        }
        binding.ok_or_else(|| CHANGED.into())
    }

    pub(super) fn bind(&mut self) -> Result<(), String> {
        self.binding = Some(
            self.manager
                .with_session_mut(self.app_sid, |s| self.target(s))
                .ok_or(CHANGED)??,
        );
        Ok(())
    }

    pub(super) async fn apply(&self) -> Result<(), String> {
        let (client, sid) = self.binding.as_ref().ok_or(CHANGED)?;
        self.check_stop()?;
        let result = client.apply_fast_mode(sid, &self.choice).await;
        self.check_stop()?;
        result
    }

    pub(super) fn standard_confirmed(&self) -> bool {
        !self.choice.enabled
            && self
                .binding
                .as_ref()
                .is_some_and(|(client, sid)| client.standard_confirmed(sid, &self.choice.model_id))
    }

    /// Re-check under the target slot lock, immediately before opening a turn.
    pub(super) fn verify(&self, s: &LiveSession) -> Result<(), String> {
        let (client, sid) = self.binding.as_ref().ok_or(CHANGED)?;
        let (current, active) = self.target(s)?;
        if sid != &active || !Arc::ptr_eq(&current, client) {
            return Err(CHANGED.into());
        }
        // Model/config updates can invalidate a cached receipt while we
        // reacquire focus. Never proceed with an unknown billing speed.
        if !self.choice.enabled
            && client.official_fast_model(&self.choice.model_id)
            && !self.standard_confirmed()
        {
            return Err(CHANGED.into());
        }
        Ok(())
    }
}

impl Drop for FastSend<'_> {
    fn drop(&mut self) {
        self.manager.pending_fast_sends.lock().remove(self.app_sid);
    }
}

#[cfg(test)]
#[path = "fast_mode_tests.rs"]
mod tests;
