//! Keep parked parents addressable during the two optional configuration RPCs.
//! A child can finish or ask permission while the user reopens its chat.
use std::sync::Arc;

use super::{connect::set_model_refusal_is_allowlist, SessionManager};
use crate::{acp_client::AcpClient, permission::PermissionPolicy, store::ComposerPrefs};

pub(super) struct WarmResume {
    acp: Arc<AcpClient>,
    process: String,
    agent: Option<String>,
    compatible: bool,
}

impl SessionManager {
    pub(super) fn warm_resume(
        &self,
        id: &str,
        prefs: &ComposerPrefs,
        route: &str,
        cwd: Option<&str>,
    ) -> Option<WarmResume> {
        let parked = self.parked.lock();
        let p = parked.get(id)?;
        // Compare the binding, not acp.cwd(): an unsandboxed prewarm can
        // have a different spawn directory.
        Some(WarmResume {
            acp: p.acp.clone(),
            process: p.process_id.clone(),
            agent: p.meta.agent_session_id.clone(),
            compatible: p.effort.as_ref() == Some(&prefs.effort)
                && p.policy == PermissionPolicy::parse(&prefs.permission_policy)
                && p.project_path.as_deref() == cwd
                && p.acp.route_provider_id() == route,
        })
    }

    /// Called under connect_lock, after making room in the live slot.
    pub(super) async fn restore_warm(
        &self,
        id: &str,
        prefs: &ComposerPrefs,
        model: &str,
        route: &str,
        cwd: Option<&str>,
    ) -> Result<bool, String> {
        let binding = {
            let _handoff = self.focus_handoff.write();
            if self.promote_background_to_live_locked(id) {
                return Ok(true);
            }
            self.warm_resume(id, prefs, route, cwd)
        };
        let Some(mut pending) = binding else {
            return Ok(false);
        };
        if pending.compatible && pending.acp.is_alive() {
            if let Some(agent) = pending.agent.as_deref() {
                // Address the exact session on shared transports. Keep the
                // parked entry intact across awaits, even on cancellation.
                if let Err(e) =
                    Self::with_soft_rpc_budget(pending.acp.set_model_for(agent, model)).await
                {
                    tracing::warn!("acp set_model on unpark: {e}");
                    if set_model_refusal_is_allowlist(&e) {
                        pending.compatible = false;
                    }
                }
                if pending.compatible {
                    if let Err(e) =
                        Self::with_soft_rpc_budget(pending.acp.set_mode_for(agent, &prefs.mode))
                            .await
                    {
                        tracing::warn!("acp set_mode on unpark soft-fail: {e}");
                    }
                }
            }
        }
        let restored = self.finish_warm_resume(id, prefs, &pending)?;
        if !restored && !self.has_other_process_tenant(&pending.process, id) {
            Self::kill_acp_bounded(&pending.acp).await;
        }
        Ok(restored)
    }

    pub(super) fn finish_warm_resume(
        &self,
        id: &str,
        prefs: &ComposerPrefs,
        pending: &WarmResume,
    ) -> Result<bool, String> {
        let _handoff = self.focus_handoff.write();
        if self.inner.lock().is_some() {
            return Err("agent_busy".into());
        }
        // Keep the actual live shell (including any pending approval) if
        // the event pump requeued the parent while we were waiting.
        let background = {
            let mut sessions = self.background.lock();
            if let Some(s) = sessions.get(id) {
                if !pending.compatible
                    || s.process_id != pending.process
                    || !s.acp.as_ref().is_some_and(|a| Arc::ptr_eq(a, &pending.acp))
                {
                    return Err("agent_busy".into());
                }
            }
            sessions.remove(id)
        };
        if let Some(s) = background {
            *self.inner.lock() = Some(s);
            return Ok(true);
        }
        {
            let parked = self.parked.lock();
            let Some(p) = parked.get(id) else {
                return Ok(false);
            };
            if p.process_id != pending.process
                || !Arc::ptr_eq(&p.acp, &pending.acp)
                || p.meta.agent_session_id != pending.agent
                || (!pending.compatible && p.acp.has_active_subagents())
            {
                return Err("agent_busy".into());
            }
        }
        let Some(mut s) = self.unpark_to_live(id) else {
            return Ok(false);
        };
        if !pending.compatible {
            tracing::info!(session = %id, "unpark requires cold spawn");
            return Ok(false);
        }
        s.model_id = Some(prefs.model_id.clone());
        s.product_mode = Some(prefs.mode.clone());
        s.meta.model_id = s.model_id.clone();
        s.meta.mode = s.product_mode.clone();
        s.meta.effort = s.effort.clone();
        s.meta.permission_policy = Some(prefs.permission_policy.clone());
        *self.inner.lock() = Some(s);
        Ok(true)
    }
}
