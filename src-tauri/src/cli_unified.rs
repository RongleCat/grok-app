//! Grok Build 2.x uses the unified host's own login. Never infer its identity
//! from an old Grok 1.x file or forward that file to its authenticate RPC.
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};

use crate::{
    account::{AccountProfile, BillingSnapshot},
    cli_probe,
};

pub fn is_unified(banner: &str) -> bool {
    cli_probe::extract_version_token(banner).is_some_and(|v| v.starts_with("2."))
}

pub fn supports_cached_token(init: &Value) -> bool {
    match init.get("authMethods").and_then(Value::as_array) {
        Some(methods) => methods.iter().any(|row| row["id"] == "cached_token"),
        None => !init
            .pointer("/_meta/agentVersion")
            .and_then(Value::as_str)
            .is_some_and(is_unified),
    }
}

async fn query(path: &str, args: &[&str], seconds: u64) -> Option<Value> {
    use tokio::io::AsyncReadExt;
    let mut cmd = crate::process_util::tokio_command(path);
    crate::process_util::apply_cli_env_tokio(&mut cmd);
    crate::proxy::apply_to_tokio_command(&mut cmd);
    cmd.arg("--no-auto-update")
        .args(args)
        .stdout(Stdio::piped())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(seconds), async {
        let mut process = cmd.spawn().ok()?;
        let mut buf = Vec::new();
        let limit = 256 * 1024;
        process
            .stdout
            .take()?
            .take(limit)
            .read_to_end(&mut buf)
            .await
            .ok()?;
        if buf.len() as u64 >= limit {
            return None;
        }
        process.wait().await.ok()?;
        // whoami also emits a structured answer when signed out.
        serde_json::from_slice(&buf).ok()
    })
    .await
    .ok()?
}

// Retry a missing transport response once. An explicit signed-out response
// is authoritative even if the CLI exited unsuccessfully.
async fn read_identity<F: std::future::Future<Output = Option<Value>>>(
    mut whoami: impl FnMut() -> F,
) -> Option<AccountProfile> {
    let data = match whoami().await {
        Some(data) => data,
        None => whoami().await?,
    };
    parse_profile(&data)
}

pub async fn profile(path: &str) -> Option<AccountProfile> {
    let p = read_identity(|| query(path, &["whoami", "--format", "json"], 6)).await?;
    // Also notice sign-in or account switches made in a separate terminal.
    static ACCOUNT: std::sync::Mutex<Option<(bool, Option<String>)>> = std::sync::Mutex::new(None);
    let identity = (p.signed_in, p.user_id.clone().or_else(|| p.email.clone()));
    let mut previous = ACCOUNT.lock().unwrap_or_else(|e| e.into_inner());
    if previous.as_ref().is_some_and(|prior| prior != &identity) {
        USAGE.clear();
        crate::models_catalog::invalidate_unified();
    }
    *previous = Some(identity);
    Some(p)
}

fn parse_usage(v: &Value) -> Option<BillingSnapshot> {
    if v["status"] != "ok" {
        return None;
    }
    let used = v["usedPercent"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)?;
    let pay = &v["payAsYouGo"];
    let reset = v["resetsAt"].as_str().map(str::to_owned);
    Some(BillingSnapshot {
        available: true,
        source: "unified".into(),
        subscription_tier: v["plan"].as_str().map(str::to_owned),
        credit_usage_percent: Some(used),
        remaining_percent: Some((100.0 - used).max(0.0)),
        resets_at: reset.clone(),
        billing_period_end: reset,
        is_unified_billing_user: Some(true),
        on_demand_used: pay["usedCents"].as_f64().map(|v| v / 100.0),
        on_demand_cap: pay["limitCents"].as_f64().map(|v| v / 100.0),
        on_demand_enabled: match pay["mode"].as_str() {
            Some("limited" | "unlimited") => Some(true),
            Some("disabled" | "off") => Some(false),
            _ => None,
        },
        fetched_at: Some(chrono::Utc::now().to_rfc3339()),
        ..Default::default()
    })
}

// Unified 2.0.31 can take 10–12 seconds for a successful usage response.
// This is a background query. Cache-only clients must never wait for it.
const USAGE_TIMEOUT_SECS: u64 = 25;

#[derive(Default)]
struct UsageCache {
    state: parking_lot::Mutex<UsageState>,
    refresh: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct UsageState {
    generation: u64,
    last: Option<LastUsage>,
}

struct LastUsage {
    path: String,
    identity: String,
    time: std::time::Instant,
    snapshot: Option<BillingSnapshot>,
}

static USAGE: std::sync::LazyLock<UsageCache> = std::sync::LazyLock::new(UsageCache::default);

impl UsageCache {
    fn clear(&self) {
        let mut state = self.state.lock();
        state.generation = state.generation.wrapping_add(1);
        state.last = None;
    }

    async fn get(
        &self,
        path: &str,
        identity: Option<&str>,
        refresh: bool,
        fetch: impl std::future::Future<Output = Option<BillingSnapshot>>,
    ) -> Option<BillingSnapshot> {
        let generation = self.state.lock().generation;
        // Only refresh requests queue. Coalesce simultaneous requests even
        // when the CLI timed out or returned an unavailable quota.
        let _guard = if refresh {
            Some(self.refresh.lock().await)
        } else {
            None
        };
        {
            let state = self.state.lock();
            if generation != state.generation {
                return None;
            }
            if let Some(row) = state
                .last
                .as_ref()
                .filter(|row| row.path == path && Some(row.identity.as_str()) == identity)
            {
                let ttl = if refresh { 5 } else { 300 };
                if row.time.elapsed() < Duration::from_secs(ttl) {
                    return row.snapshot.clone();
                }
            }
        }
        if !refresh {
            return None;
        }
        let snapshot = fetch.await;
        let mut state = self.state.lock();
        if generation != state.generation {
            return None;
        }
        state.last = identity.map(|id| LastUsage {
            path: path.into(),
            identity: id.into(),
            time: std::time::Instant::now(),
            snapshot: snapshot.clone(),
        });
        snapshot
    }
}

pub async fn usage(path: &str, profile: &AccountProfile, refresh: bool) -> Option<BillingSnapshot> {
    if !profile.signed_in {
        USAGE.clear();
        return None;
    }
    let identity = profile
        .user_id
        .as_deref()
        .or(profile.email.as_deref())
        .filter(|s| !s.trim().is_empty());
    USAGE
        .get(path, identity, refresh, async {
            parse_usage(&query(path, &["usage", "--json"], USAGE_TIMEOUT_SECS).await?)
        })
        .await
}

fn parse_profile(v: &Value) -> Option<AccountProfile> {
    let mut profile = crate::account::signed_out_profile();
    profile.auth_mode = Some("unified".into());
    profile.signed_in = v.get("isAuthenticated")?.as_bool()?;
    if profile.signed_in {
        let info = v.get("userInfo").filter(|x| x.is_object()).unwrap_or(v);
        let field = |name: &str| {
            info.get(name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        profile.email = field("email");
        profile.user_id = field("userId");
        profile.display_name = field("name").or_else(|| field("displayName")).or_else(|| {
            let name = [field("firstName"), field("lastName")]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            (!name.is_empty()).then_some(name)
        });
        profile.has_refresh = v["hasRefreshToken"].as_bool().unwrap_or_default();
    }
    Some(profile)
}

pub async fn uses_unified(path: &str) -> bool {
    let path = Path::new(path).to_owned();
    tokio::task::spawn_blocking(move || {
        cli_probe::read_version_of(&path).is_some_and(|v| is_unified(&v))
    })
    .await
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn capability_list_wins_over_cached_files() {
        assert!(is_unified(
            "grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]"
        ));
        assert!(!is_unified("grok 1.0.116 (d45bc0d81417)"));
        assert!(!supports_cached_token(
            &json!({"authMethods":[{"id":"grok.com"}]})
        ));
        assert!(!supports_cached_token(
            &json!({"_meta":{"agentVersion":"2.0.25"}})
        ));
        assert!(supports_cached_token(
            &json!({"authMethods":[{"id":"cached_token"}]})
        ));
        assert!(supports_cached_token(&json!({})));
    }

    #[test]
    fn signed_out_is_explicit_and_stale_identity_is_ignored() {
        let p = parse_profile(
            &json!({"status":"unauthenticated","isAuthenticated":false,"email":"stale"}),
        )
        .unwrap();
        assert!(!p.signed_in);
        assert!(p.email.is_none());
        assert!(parse_profile(&json!({"status":"unknown"})).is_none());
        let p=parse_profile(&json!({"isAuthenticated":true,"email":"user@example.test","accessToken":"should-not-escape"})).unwrap();
        assert!(p.signed_in);
        assert!(!serde_json::to_string(&p)
            .unwrap()
            .contains("should-not-escape"));
    }

    #[test]
    fn nested_user_info_and_quota_use_the_cli_contract() {
        let p = parse_profile(&json!({"isAuthenticated":true,"userInfo":{"firstName":"Test","lastName":"User","email":"example@example.test","userId":"user-1"}})).unwrap();
        assert_eq!(p.display_name.as_deref(), Some("Test User"));
        assert_eq!(p.user_id.as_deref(), Some("user-1"));
        assert_eq!(p.email.as_deref(), Some("example@example.test"));
        let b = parse_usage(&json!({"status":"ok","plan":"Test","usedPercent":12.5,"resetsAt":"2030-01-01T00:00:00Z","payAsYouGo":{"mode":"limited","usedCents":100,"limitCents":1500}})).unwrap();
        assert_eq!(b.remaining_percent, Some(87.5));
        assert_eq!(b.on_demand_cap, Some(15.0));
        assert_eq!(b.on_demand_used, Some(1.0));
        assert_eq!(b.subscription_tier.as_deref(), Some("Test"));
        assert!(parse_usage(&json!({"status":"error","usedPercent":0})).is_none());
        assert!(parse_usage(&json!({"status":"ok"})).is_none());
    }

    #[tokio::test]
    async fn identity_probe_retries_a_missing_reply_but_respects_explicit_logout() {
        for (replies, expected, attempts) in [
            (vec![None, Some(true)], Some(true), 2),
            (vec![Some(false), Some(true)], Some(false), 1),
            (vec![None, None, Some(true)], None, 2),
        ] {
            let mut replies = replies.into_iter();
            let mut count = 0;
            let value = read_identity(|| {
                count += 1;
                std::future::ready(
                    replies
                        .next()
                        .unwrap()
                        .map(|signed_in| json!({"isAuthenticated": signed_in})),
                )
            })
            .await;
            assert_eq!(value.map(|v| v.signed_in), expected);
            assert_eq!(count, attempts);
        }
    }

    #[tokio::test]
    async fn cache_only_queries_do_not_queue_behind_network_and_logout_rejects_late_results() {
        let cache = UsageCache::default();
        let fetch = async {
            Some(BillingSnapshot {
                available: true,
                ..Default::default()
            })
        };
        cache.get("cli", Some("A"), true, fetch).await.unwrap();
        cache.state.lock().last.as_mut().unwrap().time -= Duration::from_secs(6);
        let (started, begin) = tokio::sync::oneshot::channel();
        let (release, finish) = tokio::sync::oneshot::channel();
        let slow = cache.get("cli", Some("A"), true, async {
            started.send(()).unwrap();
            finish.await.unwrap();
            Some(BillingSnapshot::default())
        });
        let check = async {
            begin.await.unwrap();
            let known = cache
                .get("cli", Some("A"), false, async { panic!("must not query") })
                .await;
            assert!(known.unwrap().available);
            assert!(cache
                .get("cli", Some("B"), false, async { panic!("must not query") })
                .await
                .is_none());
            assert!(cache
                .get("another", Some("A"), false, async {
                    panic!("must not query")
                })
                .await
                .is_none());
            cache.clear();
            release.send(()).unwrap();
        };
        let (response, ()) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(slow, check) })
                .await
                .unwrap();
        assert!(response.is_none());
        assert!(cache.state.lock().last.is_none());
    }

    #[tokio::test]
    async fn concurrent_quota_misses_share_a_single_bounded_refresh() {
        let cache = UsageCache::default();
        let count = std::cell::Cell::new(0);
        let miss = || {
            cache.get("cli", Some("A"), true, async {
                count.set(count.get() + 1);
                tokio::task::yield_now().await;
                None
            })
        };
        let (first, second) = tokio::join!(miss(), miss());
        assert!(first.is_none() && second.is_none());
        assert_eq!(count.get(), 1);
        cache.state.lock().last.as_mut().unwrap().time -= Duration::from_secs(6);
        assert!(miss().await.is_none());
        assert_eq!(count.get(), 2);
    }

    #[tokio::test]
    #[ignore = "live read-only check for a signed-in 2.x CLI"]
    async fn installed_unified_account() {
        let path = crate::cli_probe::probe_cli(None).path.unwrap();
        let p = profile(&path).await.unwrap();
        assert!(p.signed_in && p.email.is_some());
        assert!(usage(&path, &p, true).await.unwrap().available);
        assert!(usage(&path, &p, false)
            .await
            .unwrap()
            .remaining_percent
            .is_some());
        let mut other = p.clone();
        other.user_id = Some("other".into());
        assert!(usage(&path, &other, false).await.is_none());
    }
}
