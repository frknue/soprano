//! The providers' own rate-limit endpoints — the same ones Claude Code, the
//! Codex CLI and omp read.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use chrono::DateTime;
use regex::Regex;
use serde_json::Value;

use crate::models::{
    AccountIdentity, AccountUsage, BankedReset, BankedResets, Timestamp, UsageWindow, seconds_since_epoch,
    timestamp_from_seconds,
};

/// A valid access token for an account row, used to query the provider's
/// rate-limit endpoint.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageCredential {
    pub row_id: String,
    pub identity: AccountIdentity,
    pub access_token: String,
    /// Codex: the ChatGPT account id the request is made for.
    pub account_id: Option<String>,
    /// Antigravity: `X-Aicode-Account-Track` (`"consumer"` or `"business"`),
    /// derived from `auth_method` in the CLI keyring entry.
    pub account_track: Option<String>,
}

/// Outcome of collecting usable access tokens for one provider's rows.
#[derive(Debug, Default)]
pub(crate) struct UsageCredentialsBatch {
    /// Rows with a valid access token ready to query the usage API.
    pub ready: Vec<UsageCredential>,
    /// Rows whose refresh token is expired, missing, or rejected by the provider.
    pub auth_rejected: Vec<String>,
    /// Rows whose token refresh failed transiently (for example, rate-limited or offline).
    pub refresh_errors: HashMap<String, UsageApiError>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UsageApiError {
    #[error("The usage service answered {0}.")]
    Http(u16),
    #[error("The provider rejected this account's session.")]
    AuthRejected,
    #[error("{0}")]
    PermissionDenied(String),
    #[error("The usage service rate-limited the request.")]
    RateLimited { retry_after_seconds: Option<u64> },
    #[error("The usage service sent something Soprano could not read.")]
    Unreadable,
    #[error("{0}")]
    Transport(String),
}

pub const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CLAUDE_USAGE_REQUEST_URL: &str = "https://api.anthropic.com/api/oauth/usage?skip_spend=1";
pub const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
pub const CLAUDE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CLAUDE_OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
/// User-Agent sent to Claude OAuth endpoints. Cloudflare on `platform.claude.com/v1/oauth/token`
/// immediately rate-limits `claude-code/*` with HTTP 429, whereas Claude Code's actual
/// `claude-cli/<version>` prefix is accepted across token, usage, and profile endpoints.
pub(crate) const CLAUDE_USER_AGENT: &str = "claude-cli/2.1.358 (external, cli)";
pub const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CODEX_RESETS_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
pub const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const ANTIGRAVITY_PRIMARY_ENDPOINT: &str = "https://daily-cloudcode-pa.googleapis.com";
pub const ANTIGRAVITY_SANDBOX_ENDPOINT: &str = "https://daily-cloudcode-pa.sandbox.googleapis.com";
const ANTIGRAVITY_LOAD_CODE_ASSIST_PATH: &str = "/v1internal:loadCodeAssist";
const ANTIGRAVITY_QUOTA_SUMMARY_PATH: &str = "/v1internal:retrieveUserQuotaSummary";
const ANTIGRAVITY_FETCH_MODELS_PATH: &str = "/v1internal:fetchAvailableModels";

/// Tokens returned by a provider's OAuth refresh-token exchange.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshedToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub expires_in_seconds: Option<u64>,
    pub refresh_token_expires_in_seconds: Option<u64>,
    pub scopes: Option<Vec<String>>,
}

/// Refreshes an expired Claude Code OAuth access token using its refresh token.
pub fn refresh_claude_token(refresh_token: &str) -> Result<RefreshedToken, UsageApiError> {
    refresh_claude_token_with_scopes(refresh_token, &[])
}

/// Refreshes an expired Claude Code OAuth access token, preserving granted scopes when known.
pub fn refresh_claude_token_with_scopes(
    refresh_token: &str,
    scopes: &[String],
) -> Result<RefreshedToken, UsageApiError> {
    let body = claude_refresh_body(refresh_token, scopes);
    let headers = claude_refresh_headers();
    let data = post_oauth_token(CLAUDE_TOKEN_URL, &headers, &body)?;
    parse_refreshed_token(&data)
}

pub(crate) fn claude_refresh_body(refresh_token: &str, scopes: &[String]) -> Vec<u8> {
    let mut payload = serde_json::json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLAUDE_OAUTH_CLIENT_ID,
    });
    if !scopes.is_empty()
        && let Some(object) = payload.as_object_mut()
    {
        object.insert("scope".into(), Value::String(scopes.join(" ")));
    }
    payload.to_string().into_bytes()
}

pub(crate) fn claude_refresh_headers() -> Vec<(&'static str, String)> {
    vec![
        ("Content-Type", "application/json".to_owned()),
        ("Accept", "application/json".to_owned()),
        ("User-Agent", CLAUDE_USER_AGENT.to_owned()),
    ]
}

/// Refreshes an expired Codex CLI OAuth access token using its refresh token.
pub fn refresh_codex_token(refresh_token: &str) -> Result<RefreshedToken, UsageApiError> {
    let body = format!(
        "grant_type=refresh_token&client_id={CODEX_OAUTH_CLIENT_ID}&refresh_token={}",
        form_encode(refresh_token)
    )
    .into_bytes();
    let headers = vec![
        ("Content-Type", "application/x-www-form-urlencoded".to_owned()),
        ("Accept", "application/json".to_owned()),
        ("User-Agent", "codex-cli".to_owned()),
    ];
    let data = post_oauth_token(CODEX_TOKEN_URL, &headers, &body)?;
    parse_refreshed_token(&data)
}

pub fn parse_refreshed_token(data: &[u8]) -> Result<RefreshedToken, UsageApiError> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(data) else {
        return Err(UsageApiError::Unreadable);
    };
    let access_token = object
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or(UsageApiError::Unreadable)?
        .to_owned();
    let refresh_token =
        object.get("refresh_token").and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_owned);
    let id_token =
        object.get("id_token").and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_owned);
    let expires_in_seconds = object
        .get("expires_in")
        .and_then(number)
        .and_then(|n| if n.is_finite() && n > 0.0 { Some(n.round() as u64) } else { None });
    let refresh_token_expires_in_seconds = object
        .get("refresh_token_expires_in")
        .and_then(number)
        .and_then(|n| if n.is_finite() && n > 0.0 { Some(n.round() as u64) } else { None });
    let scopes = object
        .get("scope")
        .and_then(Value::as_str)
        .map(|raw| raw.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
        .filter(|list| !list.is_empty());
    Ok(RefreshedToken {
        access_token,
        refresh_token,
        id_token,
        expires_in_seconds,
        refresh_token_expires_in_seconds,
        scopes,
    })
}

fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn claude_usage(access_token: &str) -> Result<AccountUsage, UsageApiError> {
    let headers = claude_headers(access_token);
    let data = match get_with_error_body(CLAUDE_USAGE_REQUEST_URL, &headers) {
        Ok(data) => data,
        Err((403, body)) => {
            if let Some((code, reason)) = parse_claude_permission_error(&body) {
                if code.as_deref() == Some("oauth_not_allowed_for_organization")
                    && let Ok(profile_data) = get(CLAUDE_PROFILE_URL, &headers)
                    && parse_claude_subscription_status(&profile_data).as_deref() == Some("past_due")
                {
                    return Err(UsageApiError::PermissionDenied("subscription past due".to_owned()));
                }
                return Err(UsageApiError::PermissionDenied(reason));
            }
            return Err(UsageApiError::Http(403));
        }
        Err((status, _)) => return Err(UsageApiError::Http(status)),
    }?;
    parse_claude_usage(&data, chrono::Utc::now())
}

/// Who an access token belongs to: proof of identity independent of the
/// files that merely claim it.
pub fn claude_profile(access_token: &str) -> Result<AccountIdentity, UsageApiError> {
    let data = get(CLAUDE_PROFILE_URL, &claude_headers(access_token))?;
    parse_claude_profile(&data).ok_or(UsageApiError::Unreadable)
}

fn codex_headers(access_token: &str, account_id: Option<&str>) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("Authorization", format!("Bearer {access_token}")),
        ("User-Agent", "codex-cli".to_owned()),
        ("Accept", "application/json".to_owned()),
    ];
    if let Some(account_id) = account_id {
        headers.push(("ChatGPT-Account-Id", account_id.to_owned()));
    }
    headers
}

pub fn codex_usage(access_token: &str, account_id: Option<&str>) -> Result<AccountUsage, UsageApiError> {
    let headers = codex_headers(access_token, account_id);
    let data = get(CODEX_USAGE_URL, &headers)?;
    let mut usage = parse_codex_usage(&data, chrono::Utc::now())?;
    // The summary is part of normal polling. Details are optional and must never
    // hide the usage windows if the second endpoint is temporarily unavailable.
    if usage.resets.as_ref().is_some_and(|r| r.available > 0)
        && let Ok(details) = get(CODEX_RESETS_URL, &headers)
        && let Some(resets) = parse_codex_resets(&details, chrono::Utc::now())
    {
        usage.resets = Some(resets);
    }
    Ok(usage)
}

fn parse_codex_resets(data: &[u8], now: Timestamp) -> Option<BankedResets> {
    let data: Value = serde_json::from_slice(data).ok()?;
    let available = data["available_count"].as_u64()?;
    let mut credits = Vec::new();
    for credit in data["credits"].as_array()? {
        if credit["status"] != "available" || credit["reset_type"] != "codex_rate_limits" {
            continue;
        }
        let Some(id) = credit["id"].as_str().filter(|id| !id.is_empty()) else { continue };
        let expires_at = match &credit["expires_at"] {
            Value::Null => None,
            value => match date(value) {
                Some(expiry) if expiry > now => Some(expiry),
                _ => continue,
            },
        };
        let title =
            credit["title"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Codex reset");
        credits.push(BankedReset { id: id.into(), title: title.into(), expires_at });
    }
    credits.sort_by_key(|r| (r.expires_at.is_none(), r.expires_at));
    credits.truncate(available as usize);
    Some(BankedResets { available, credits })
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResetResult {
    Reset,
    AlreadyRedeemed,
    NothingToReset,
    NoCredit,
}

pub(crate) fn redeem_codex_reset(
    credential: &UsageCredential,
    credit_id: &str,
) -> Result<ResetResult, UsageApiError> {
    let mut headers = codex_headers(&credential.access_token, credential.account_id.as_deref());
    headers.push(("Content-Type", "application/json".into()));
    let body = serde_json::json!({
        "redeem_request_id": uuid::Uuid::new_v4().to_string(),
        "credit_id": credit_id,
    });
    let data = post(&format!("{CODEX_RESETS_URL}/consume"), &headers, body.to_string().as_bytes())?;
    parse_reset_result(&data)
}

fn parse_reset_result(data: &[u8]) -> Result<ResetResult, UsageApiError> {
    #[derive(serde::Deserialize)]
    struct Response {
        code: ResetResult,
    }
    serde_json::from_slice::<Response>(data)
        .map(|response| response.code)
        .map_err(|_| UsageApiError::Unreadable)
}

/// Fetches Antigravity quota windows via Cloud Code Assist: resolves the account's
/// `cloudaicompanionProject` through `loadCodeAssist`, then reads `retrieveUserQuotaSummary`
/// (falling back to `fetchAvailableModels`).
pub fn antigravity_usage(access_token: &str) -> Result<AccountUsage, UsageApiError> {
    antigravity_usage_with_track(access_token, None)
}

/// Fetches Antigravity quota windows, sending `X-Aicode-Account-Track` (defaulting to
/// `"consumer"`) so unified OAuth accounts resolve `cloudaicompanionProject` and return
/// real per-pool quota buckets instead of un-routed placeholder models.
pub fn antigravity_usage_with_track(
    access_token: &str,
    account_track: Option<&str>,
) -> Result<AccountUsage, UsageApiError> {
    let headers = antigravity_headers(access_token, account_track);
    let load_body = br#"{"metadata":{"ideType":"ANTIGRAVITY"}}"#;
    let project_id = post_antigravity(ANTIGRAVITY_LOAD_CODE_ASSIST_PATH, &headers, load_body)
        .ok()
        .and_then(|data| parse_antigravity_project(&data));
    let quota_body = match project_id {
        Some(project) => serde_json::json!({ "project": project }).to_string().into_bytes(),
        None => b"{}".to_vec(),
    };
    let now = chrono::Utc::now();
    if let Ok(summary_data) = post_antigravity(ANTIGRAVITY_QUOTA_SUMMARY_PATH, &headers, &quota_body)
        && let Ok(usage) = parse_antigravity_quota_summary(&summary_data, now)
    {
        return Ok(usage);
    }
    let models_data = post_antigravity(ANTIGRAVITY_FETCH_MODELS_PATH, &headers, &quota_body)?;
    parse_antigravity_models_usage(&models_data, now)
}

// MARK: - Parsing

/// `{"five_hour": {"utilization": 9, "resets_at": "…"}, "seven_day": …}`;
/// utilization is a percentage.
pub fn parse_claude_usage(data: &[u8], now: Timestamp) -> Result<AccountUsage, UsageApiError> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(data) else {
        return Err(UsageApiError::Unreadable);
    };
    let buckets = [
        ("five_hour", "5h"),
        ("seven_day", "7d"),
        ("seven_day_opus", "7d opus"),
        ("seven_day_sonnet", "7d sonnet"),
    ];
    let mut windows = Vec::new();
    for (key, label) in buckets {
        let Some(entry) = object.get(key).and_then(Value::as_object) else { continue };
        let Some(utilization) = entry.get("utilization").and_then(number) else { continue };
        windows.push(UsageWindow {
            label: label.to_owned(),
            used_fraction: utilization.max(0.0) / 100.0,
            resets_at: entry.get("resets_at").and_then(date),
        });
    }
    if windows.is_empty()
        && let Some(limits) = object.get("limits").and_then(Value::as_array)
    {
        for entry in limits.iter().filter_map(Value::as_object) {
            let label = match entry.get("kind").and_then(Value::as_str) {
                Some("five_hour") => "5h",
                Some("weekly_all") => "7d",
                _ => continue,
            };
            let Some(percent) = entry
                .get("percent_precise")
                .and_then(number)
                .or_else(|| entry.get("percent").and_then(number))
            else {
                continue;
            };
            windows.push(UsageWindow {
                label: label.to_owned(),
                used_fraction: percent.max(0.0) / 100.0,
                resets_at: entry.get("resets_at").and_then(date),
            });
        }
    }
    if windows.is_empty() {
        return Err(UsageApiError::Unreadable);
    }
    Ok(AccountUsage { windows, resets: None, fetched_at: now })
}

/// `{"account": {"email": …}, "organization": {"uuid": …}}`.
pub fn parse_claude_profile(data: &[u8]) -> Option<AccountIdentity> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(data) else { return None };
    let account = object.get("account").and_then(Value::as_object);
    let organization = object.get("organization").and_then(Value::as_object);
    let field = |key: &str| account.and_then(|account| account.get(key)).and_then(Value::as_str);
    let email = field("email")
        .or_else(|| field("email_address"))
        .or_else(|| object.get("email").and_then(Value::as_str))?;
    if email.is_empty() {
        return None;
    }
    let organization_id = organization
        .and_then(|organization| organization.get("uuid"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(AccountIdentity::new(email, organization_id))
}

/// `{"rate_limit": {"primary_window": {"used_percent": 15,
/// "limit_window_seconds": 604800, "reset_at": 1791959189}, …}}`.
pub fn parse_codex_usage(data: &[u8], now: Timestamp) -> Result<AccountUsage, UsageApiError> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(data) else {
        return Err(UsageApiError::Unreadable);
    };
    let resets = object
        .get("rate_limit_reset_credits")
        .and_then(|summary| summary.get("available_count")?.as_u64())
        .map(|available| BankedResets { available, credits: Vec::new() });
    let rate_limit = object.get("rate_limit").and_then(Value::as_object);
    let mut windows = Vec::new();
    for key in ["primary_window", "secondary_window"] {
        let Some(entry) = rate_limit.and_then(|limit| limit.get(key)).and_then(Value::as_object) else {
            continue;
        };
        let Some(used_percent) = entry.get("used_percent").and_then(number) else { continue };
        let seconds = entry.get("limit_window_seconds").and_then(number);
        let mut resets_at = entry.get("reset_at").and_then(date);
        if resets_at.is_none()
            && let Some(after) = entry.get("reset_after_seconds").and_then(number)
        {
            resets_at = timestamp_from_seconds(seconds_since_epoch(&now) + after);
        }
        let label = match seconds {
            Some(seconds) => window_label(seconds),
            None if key == "primary_window" => "primary".to_owned(),
            None => "secondary".to_owned(),
        };
        windows.push(UsageWindow { label, used_fraction: used_percent.clamp(0.0, 100.0) / 100.0, resets_at });
    }
    if windows.is_empty()
        && let Some(limits) = object.get("limits").and_then(Value::as_array)
    {
        for entry in limits.iter().filter_map(Value::as_object) {
            let label = match entry.get("kind").and_then(Value::as_str) {
                Some("five_hour") => "5h",
                Some("weekly_all") => "7d",
                _ => continue,
            };
            let Some(percent) = entry
                .get("percent_precise")
                .and_then(number)
                .or_else(|| entry.get("percent").and_then(number))
            else {
                continue;
            };
            windows.push(UsageWindow {
                label: label.to_owned(),
                used_fraction: percent.max(0.0) / 100.0,
                resets_at: entry.get("resets_at").and_then(date),
            });
        }
    }
    if windows.is_empty() && resets.is_none() {
        return Err(UsageApiError::Unreadable);
    }
    Ok(AccountUsage { windows, resets, fetched_at: now })
}

/// "5h" for 18 000 s, "7d" for 604 800 s.
pub fn window_label(seconds: f64) -> String {
    let hours = (seconds / 3600.0).round() as i64;
    if hours < 24 || hours % 24 != 0 { format!("{hours}h") } else { format!("{}d", hours / 24) }
}

/// Extracts `cloudaicompanionProject` from a `loadCodeAssist` response.
pub fn parse_antigravity_project(data: &[u8]) -> Option<String> {
    let Value::Object(object) = serde_json::from_slice::<Value>(data).ok()? else { return None };
    object.get("cloudaicompanionProject").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Parses `retrieveUserQuotaSummary` (`{"groups": [{"displayName": ..., "buckets": [...]}]}` or
/// top-level `buckets`) into percentage windows per quota pool (e.g. `5h gemini`, `7d gemini`,
/// `5h claude/gpt`, `7d claude/gpt`).
pub fn parse_antigravity_quota_summary(data: &[u8], now: Timestamp) -> Result<AccountUsage, UsageApiError> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(data) else {
        return Err(UsageApiError::Unreadable);
    };
    let mut windows: Vec<UsageWindow> = Vec::new();
    let mut push_bucket = |group_name: Option<&str>, bucket: &serde_json::Map<String, Value>| {
        if bucket.get("disabled").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let Some(remaining) = bucket.get("remainingFraction").and_then(number) else { return };
        let remaining = remaining.clamp(0.0, 1.0);
        let used_fraction = (1.0 - remaining).clamp(0.0, 1.0);
        let resets_at = bucket.get("resetTime").and_then(date);
        let window_raw =
            bucket.get("window").or_else(|| bucket.get("refreshWindowLabel")).and_then(Value::as_str);
        let display_raw = bucket.get("displayName").and_then(Value::as_str);
        let bucket_id = bucket.get("bucketId").and_then(Value::as_str).unwrap_or("");
        let window_short = classify_antigravity_window(window_raw, display_raw, resets_at.as_ref(), &now);
        let family = antigravity_bucket_family(group_name, bucket_id);
        let label = match family {
            Some(family) => format!("{window_short} {family}"),
            None => window_short.to_owned(),
        };
        if let Some(existing) = windows.iter_mut().find(|w| w.label == label) {
            if used_fraction > existing.used_fraction {
                existing.used_fraction = used_fraction;
            }
            if existing.resets_at.is_none() {
                existing.resets_at = resets_at;
            }
        } else {
            windows.push(UsageWindow { label, used_fraction, resets_at });
        }
    };

    let groups = object.get("groups").and_then(Value::as_array);
    let mut found_grouped = false;
    if let Some(groups) = groups {
        for group in groups.iter().filter_map(Value::as_object) {
            let group_name = group.get("displayName").and_then(Value::as_str);
            if let Some(buckets) = group.get("buckets").and_then(Value::as_array) {
                for bucket in buckets.iter().filter_map(Value::as_object) {
                    found_grouped = true;
                    push_bucket(group_name, bucket);
                }
            }
        }
    }
    if !found_grouped && let Some(buckets) = object.get("buckets").and_then(Value::as_array) {
        for bucket in buckets.iter().filter_map(Value::as_object) {
            push_bucket(None, bucket);
        }
    }
    if windows.is_empty()
        && let Some(limits) = object.get("limits").and_then(Value::as_array)
    {
        for entry in limits.iter().filter_map(Value::as_object) {
            let label = match entry.get("kind").and_then(Value::as_str) {
                Some("five_hour") => "5h",
                Some("weekly_all") => "7d",
                _ => continue,
            };
            let Some(percent) = entry
                .get("percent_precise")
                .and_then(number)
                .or_else(|| entry.get("percent").and_then(number))
            else {
                continue;
            };
            windows.push(UsageWindow {
                label: label.to_owned(),
                used_fraction: percent.max(0.0) / 100.0,
                resets_at: entry.get("resets_at").and_then(date),
            });
        }
    }
    if windows.is_empty() {
        return Err(UsageApiError::Unreadable);
    }
    Ok(AccountUsage { windows, resets: None, fetched_at: now })
}

/// Fallback parser for `fetchAvailableModels` (`{"models": {"...": {"quotaInfo": ...}}}`),
/// deduplicating shared model-family quota pools and preferring the tightest window per pool.
pub fn parse_antigravity_models_usage(data: &[u8], now: Timestamp) -> Result<AccountUsage, UsageApiError> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(data) else {
        return Err(UsageApiError::Unreadable);
    };
    let Some(models) = object.get("models").and_then(Value::as_object) else {
        return Err(UsageApiError::Unreadable);
    };
    let mut entries: Vec<(String, String, f64, Option<Timestamp>)> = Vec::new();
    for (_model_id, info) in models {
        let Some(info) = info.as_object() else { continue };
        let family = antigravity_model_family(info);
        let mut collect = |quota: &serde_json::Map<String, Value>, hint: Option<&str>| {
            let resets_at = quota.get("resetTime").and_then(date);
            let remaining = quota
                .get("remainingFraction")
                .and_then(number)
                .map(|r| r.clamp(0.0, 1.0))
                .or_else(|| resets_at.is_some().then_some(0.0));
            let Some(remaining) = remaining else { return };
            let used_fraction = (1.0 - remaining).clamp(0.0, 1.0);
            let window_id = quota.get("windowId").and_then(Value::as_str).or(hint);
            let window_label = quota.get("windowLabel").and_then(Value::as_str);
            let window_short =
                classify_antigravity_window(window_id, window_label, resets_at.as_ref(), &now).to_owned();
            entries.push((family.to_owned(), window_short, used_fraction, resets_at));
        };
        for (key, hint) in [
            ("quotaInfo", None),
            ("quotaInfos", None),
            ("dailyQuotaInfo", Some("daily")),
            ("dailyQuotaInfos", Some("daily")),
            ("weeklyQuotaInfo", Some("weekly")),
            ("weeklyQuotaInfos", Some("weekly")),
        ] {
            match info.get(key) {
                Some(Value::Object(q)) => collect(q, hint),
                Some(Value::Array(arr)) => {
                    for q in arr.iter().filter_map(Value::as_object) {
                        collect(q, hint);
                    }
                }
                _ => {}
            }
        }
        for map_key in ["quotaInfoByWindow", "quotaInfosByWindow"] {
            if let Some(map) = info.get(map_key).and_then(Value::as_object) {
                for (win_key, val) in map {
                    match val {
                        Value::Object(q) => collect(q, Some(win_key)),
                        Value::Array(arr) => {
                            for q in arr.iter().filter_map(Value::as_object) {
                                collect(q, Some(win_key));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    // Skip unmetered entries (no resetTime) for a family that has metered entries.
    let metered_families: std::collections::HashSet<&str> = entries
        .iter()
        .filter(|(_, _, _, reset)| reset.is_some())
        .map(|(family, _, _, _)| family.as_str())
        .collect();
    let mut windows: Vec<UsageWindow> = Vec::new();
    for (family, window_short, used_fraction, resets_at) in &entries {
        if resets_at.is_none() && metered_families.contains(family.as_str()) {
            continue;
        }
        let label = if family.is_empty() { window_short.clone() } else { format!("{window_short} {family}") };
        if let Some(existing) = windows.iter_mut().find(|w| w.label == label) {
            if *used_fraction > existing.used_fraction {
                existing.used_fraction = *used_fraction;
            }
            if existing.resets_at.is_none() {
                existing.resets_at = *resets_at;
            }
        } else {
            windows.push(UsageWindow { label, used_fraction: *used_fraction, resets_at: *resets_at });
        }
    }
    if windows.is_empty()
        && let Some(limits) = object.get("limits").and_then(Value::as_array)
    {
        for entry in limits.iter().filter_map(Value::as_object) {
            let label = match entry.get("kind").and_then(Value::as_str) {
                Some("five_hour") => "5h",
                Some("weekly_all") => "7d",
                _ => continue,
            };
            let Some(percent) = entry
                .get("percent_precise")
                .and_then(number)
                .or_else(|| entry.get("percent").and_then(number))
            else {
                continue;
            };
            windows.push(UsageWindow {
                label: label.to_owned(),
                used_fraction: percent.max(0.0) / 100.0,
                resets_at: entry.get("resets_at").and_then(date),
            });
        }
    }
    if windows.is_empty() {
        return Err(UsageApiError::Unreadable);
    }
    Ok(AccountUsage { windows, resets: None, fetched_at: now })
}

fn classify_antigravity_window(
    window_id: Option<&str>,
    display_name: Option<&str>,
    resets_at: Option<&Timestamp>,
    now: &Timestamp,
) -> &'static str {
    let source = format!("{} {}", window_id.unwrap_or(""), display_name.unwrap_or("")).to_lowercase();
    if source.contains("week")
        || source.contains("7d")
        || source.contains("7 day")
        || source.contains("7_day")
    {
        return "7d";
    }
    if source.contains("5h")
        || source.contains("five hour")
        || source.contains("five_hour")
        || source.contains("5 hour")
        || source.contains("5_hour")
    {
        return "5h";
    }
    if source.contains("day") || source.contains("daily") || source.contains("24h") {
        return "24h";
    }
    if let Some(resets_at) = resets_at {
        let secs = seconds_since_epoch(resets_at) - seconds_since_epoch(now);
        if secs > 86_400.0 {
            return "7d";
        }
        if secs > 0.0 && secs <= 5.5 * 3600.0 {
            return "5h";
        }
    }
    "5h"
}

fn antigravity_bucket_family(group_name: Option<&str>, bucket_id: &str) -> Option<&'static str> {
    let id = bucket_id.to_lowercase();
    let group = group_name.unwrap_or("").to_lowercase();
    if id.starts_with("gemini-argon-") {
        return Some("argon");
    }
    if id.starts_with("gemini-") || group.contains("gemini") {
        return Some("gemini");
    }
    if id.starts_with("3p-")
        || id.contains("claude")
        || id.contains("gpt")
        || group.contains("claude")
        || group.contains("gpt")
        || group.contains("third party")
    {
        return Some("claude/gpt");
    }
    None
}

fn antigravity_model_family(info: &serde_json::Map<String, Value>) -> &'static str {
    match info.get("modelProvider").or_else(|| info.get("apiProvider")).and_then(Value::as_str) {
        Some("MODEL_PROVIDER_GOOGLE" | "API_PROVIDER_GOOGLE_GEMINI") => "gemini",
        Some(
            "MODEL_PROVIDER_ANTHROPIC"
            | "API_PROVIDER_ANTHROPIC_VERTEX"
            | "MODEL_PROVIDER_OPENAI"
            | "API_PROVIDER_OPENAI_VERTEX",
        ) => "claude/gpt",
        _ => "",
    }
}

// MARK: - Helpers

pub(crate) fn antigravity_headers(
    access_token: &str,
    account_track: Option<&str>,
) -> Vec<(&'static str, String)> {
    let (os, arch) = if cfg!(target_os = "macos") {
        ("darwin", "arm64")
    } else if cfg!(target_os = "windows") {
        ("windows", "amd64")
    } else {
        ("linux", "amd64")
    };
    let track = account_track.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("consumer");
    vec![
        ("Authorization", format!("Bearer {access_token}")),
        ("Content-Type", "application/json".to_owned()),
        ("X-Aicode-Account-Track", track.to_owned()),
        (
            "User-Agent",
            format!("antigravity/cli/1.6.4 (aidev_client; os_type={os}; arch={arch}; auth_method={track})"),
        ),
    ]
}

fn post_antigravity(path: &str, headers: &[(&str, String)], body: &[u8]) -> Result<Vec<u8>, UsageApiError> {
    let mut last_error = UsageApiError::Unreadable;
    for endpoint in [ANTIGRAVITY_PRIMARY_ENDPOINT, ANTIGRAVITY_SANDBOX_ENDPOINT] {
        let url = format!("{endpoint}{path}");
        match post(&url, headers, body) {
            Ok(data) => return Ok(data),
            Err(UsageApiError::RateLimited { retry_after_seconds }) => {
                last_error = UsageApiError::RateLimited { retry_after_seconds };
            }
            Err(UsageApiError::Http(status)) if matches!(status, 429 | 500 | 502 | 503 | 504) => {
                last_error = UsageApiError::Http(status);
            }
            Err(UsageApiError::Transport(msg)) => {
                last_error = UsageApiError::Transport(msg);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error)
}

/// Shared HTTP agent reused across all provider usage and OAuth token requests so TLS
/// sessions and keep-alive connections are pooled instead of rebuilt per request.
static HTTP_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .into()
});

fn post_oauth_token(url: &str, headers: &[(&str, String)], body: &[u8]) -> Result<Vec<u8>, UsageApiError> {
    let mut request = HTTP_AGENT.post(url);
    for (field, value) in headers {
        request = request.header(*field, value);
    }
    let mut response = request.send(body).map_err(|error| UsageApiError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    if status == 429 {
        return Err(UsageApiError::RateLimited { retry_after_seconds: parse_retry_after(&response) });
    }
    let bytes =
        response.body_mut().read_to_vec().map_err(|error| UsageApiError::Transport(error.to_string()))?;
    if !(200..300).contains(&status) {
        if is_oauth_auth_rejected(status, &bytes) {
            return Err(UsageApiError::AuthRejected);
        }
        return Err(UsageApiError::Http(status));
    }
    Ok(bytes)
}

/// Returns true when an OAuth token-refresh response definitively rejects the refresh token
/// (expired, revoked, or reused) rather than failing transiently.
pub(crate) fn is_oauth_auth_rejected(status: u16, body: &[u8]) -> bool {
    if status == 401 {
        return true;
    }
    if status != 400 {
        return false;
    }
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let code = object
        .get("error")
        .and_then(|err| match err {
            Value::String(s) => Some(s.as_str()),
            Value::Object(nested) => nested.get("code").and_then(Value::as_str),
            _ => None,
        })
        .unwrap_or("");
    matches!(
        code,
        "invalid_grant"
            | "invalid_token"
            | "refresh_token_expired"
            | "refresh_token_reused"
            | "token_revoked"
            | "unauthorized"
    )
}

fn post(url: &str, headers: &[(&str, String)], body: &[u8]) -> Result<Vec<u8>, UsageApiError> {
    let mut request = HTTP_AGENT.post(url);
    for (field, value) in headers {
        request = request.header(*field, value);
    }
    let mut response = request.send(body).map_err(|error| UsageApiError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    if status == 429 {
        return Err(UsageApiError::RateLimited { retry_after_seconds: parse_retry_after(&response) });
    }
    if !(200..300).contains(&status) {
        return Err(UsageApiError::Http(status));
    }
    response.body_mut().read_to_vec().map_err(|error| UsageApiError::Transport(error.to_string()))
}

pub(crate) fn claude_headers(access_token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", format!("Bearer {access_token}")),
        ("anthropic-beta", "oauth-2025-04-20".to_owned()),
        ("User-Agent", CLAUDE_USER_AGENT.to_owned()),
        ("Accept", "application/json".to_owned()),
    ]
}

fn get(url: &str, headers: &[(&str, String)]) -> Result<Vec<u8>, UsageApiError> {
    match get_with_error_body(url, headers) {
        Ok(result) => result,
        Err((status, _)) => Err(UsageApiError::Http(status)),
    }
}

/// Like [`get`], but returns `Err((status, body))` for non-2xx/non-429 HTTP responses so
/// callers can inspect provider error codes (such as Claude's 403 organization/billing block).
fn get_with_error_body(
    url: &str,
    headers: &[(&str, String)],
) -> Result<Result<Vec<u8>, UsageApiError>, (u16, Vec<u8>)> {
    let mut request = HTTP_AGENT.get(url);
    for (field, value) in headers {
        request = request.header(*field, value);
    }
    let mut response = match request.call() {
        Ok(response) => response,
        Err(error) => return Ok(Err(UsageApiError::Transport(error.to_string()))),
    };
    let status = response.status().as_u16();
    if status == 429 {
        return Ok(Err(UsageApiError::RateLimited { retry_after_seconds: parse_retry_after(&response) }));
    }
    let bytes = match response.body_mut().read_to_vec() {
        Ok(bytes) => bytes,
        Err(error) => return Ok(Err(UsageApiError::Transport(error.to_string()))),
    };
    if !(200..300).contains(&status) {
        return Err((status, bytes));
    }
    Ok(Ok(bytes))
}

/// Parses a Claude HTTP 403 error body into `(error_code, user_facing_notice)`.
pub(crate) fn parse_claude_permission_error(body: &[u8]) -> Option<(Option<String>, String)> {
    let Value::Object(object) = serde_json::from_slice::<Value>(body).ok()? else { return None };
    let error = object.get("error").and_then(Value::as_object)?;
    let code = error
        .get("details")
        .and_then(Value::as_object)
        .and_then(|details| details.get("error_code"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if code.as_deref() == Some("oauth_not_allowed_for_organization") {
        return Some((code, "OAuth not allowed for organization".to_owned()));
    }
    if error.get("type").and_then(Value::as_str) == Some("permission_error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("usage access denied");
        return Some((code, message.to_owned()));
    }
    None
}

/// Extracts `organization.subscription_status` (for example `"past_due"`) from `/api/oauth/profile`.
pub(crate) fn parse_claude_subscription_status(body: &[u8]) -> Option<String> {
    let Value::Object(object) = serde_json::from_slice::<Value>(body).ok()? else { return None };
    object
        .get("organization")
        .and_then(Value::as_object)
        .and_then(|org| org.get("subscription_status"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_retry_after<B>(response: &ureq::http::Response<B>) -> Option<u64> {
    response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
}

/// A number, or a string holding one.
pub fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

static FRACTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.\d+").expect("valid pattern"));

/// ISO 8601 text (with or without fractional seconds), or epoch seconds or
/// milliseconds — the providers use all three.
pub fn date(value: &Value) -> Option<Timestamp> {
    if let Value::Number(number) = value {
        let seconds = number.as_f64()?;
        return timestamp_from_seconds(if seconds > 10_000_000_000.0 { seconds / 1000.0 } else { seconds });
    }
    let text = value.as_str().filter(|text| !text.is_empty())?;
    if let Ok(date) = DateTime::parse_from_rfc3339(text) {
        return Some(date.to_utc());
    }
    DateTime::parse_from_rfc3339(&FRACTION.replace_all(text, "")).ok().map(|date| date.to_utc())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: f64) -> Timestamp {
        timestamp_from_seconds(seconds).unwrap()
    }

    #[test]
    fn claude_usage_converts_percentages_and_microsecond_timestamps() {
        let json = r#"{
          "five_hour": { "utilization": 16.0, "resets_at": "2026-10-09T03:00:00.123456+00:00" },
          "seven_day": { "utilization": 12, "resets_at": "2026-10-15T10:00:00Z" },
          "seven_day_opus": null
        }"#;
        let usage = parse_claude_usage(json.as_bytes(), at(0.0)).unwrap();

        assert_eq!(usage.windows.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(), ["5h", "7d"]);
        assert_eq!(usage.windows[0].used_fraction, 0.16);
        let reset = usage.windows[0].resets_at.unwrap();
        assert!((seconds_since_epoch(&reset) - 1_791_514_800.0).abs() < 1.0);
        assert_eq!(usage.tightest().map(|w| w.label.as_str()), Some("5h"));
    }

    #[test]
    fn codex_usage_labels_windows_by_their_length_and_reads_epoch_resets() {
        let json = r#"{
          "plan_type": "pro",
          "rate_limit": {
            "primary_window": { "used_percent": 15, "limit_window_seconds": 604800, "reset_at": 1791959189 },
            "secondary_window": { "used_percent": 140, "limit_window_seconds": 18000, "reset_after_seconds": 60 }
          }
        }"#;
        let now = at(1_000.0);
        let usage = parse_codex_usage(json.as_bytes(), now).unwrap();

        assert_eq!(usage.windows.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(), ["7d", "5h"]);
        assert_eq!(usage.windows[0].resets_at, Some(at(1_791_959_189.0)));
        // Percentages past 100 are clamped, as the Codex CLI shows them.
        assert_eq!(usage.windows[1].used_fraction, 1.0);
        assert_eq!(usage.windows[1].resets_at, Some(at(1_060.0)));
    }

    #[test]
    fn codex_banked_resets_are_separate_from_window_timers_and_paid_credits() {
        let now = at(100.0);
        let usage = parse_codex_usage(
            br#"{
            "rate_limit":{"primary_window":{"used_percent":80,"reset_at":500}},
            "credits":{"balance":42},
            "rate_limit_reset_credits":{"available_count":3}
        }"#,
            now,
        )
        .unwrap();
        assert_eq!(usage.resets.unwrap().available, 3);
        assert_eq!(usage.windows[0].resets_at, Some(at(500.0)));
        let resets = parse_codex_resets(br#"{"available_count":3,"credits":[
            {"id":"no-expiry","reset_type":"codex_rate_limits","status":"available","expires_at":null},
            {"id":"spent","reset_type":"codex_rate_limits","status":"redeemed"},
            {"id":"other","reset_type":"other","status":"available"},
            {"id":"expired","reset_type":"codex_rate_limits","status":"available","expires_at":100},
            {"id":"invalid","reset_type":"codex_rate_limits","status":"available","expires_at":"bad"},
            {"id":"first","reset_type":"codex_rate_limits","status":"available","title":"Full reset","expires_at":"1970-01-01T00:05:00Z"}
        ]}"#, now).unwrap();
        assert_eq!(resets.available, 3);
        assert_eq!(resets.credits.len(), 2);
        assert_eq!(resets.credits[0].id, "first");
        assert_eq!(resets.credits[0].expires_at, Some(at(300.0)));
        assert_eq!(resets.credits[1].id, "no-expiry");
        assert!(parse_codex_resets(b"{}", now).is_none());
    }

    #[test]
    fn codex_reports_whether_a_reset_actually_applied() {
        for (code, expected) in [
            ("reset", ResetResult::Reset),
            ("already_redeemed", ResetResult::AlreadyRedeemed),
            ("no_credit", ResetResult::NoCredit),
            ("nothing_to_reset", ResetResult::NothingToReset),
        ] {
            let body = serde_json::json!({"code":code}).to_string();
            assert_eq!(parse_reset_result(body.as_bytes()), Ok(expected));
        }
        assert_eq!(parse_reset_result(br#"{"code":"unknown"}"#), Err(UsageApiError::Unreadable));
    }

    #[test]
    fn a_claude_profile_names_the_account_and_its_organization() {
        let identity =
            parse_claude_profile(br#"{"account":{"email_address":"a@b.c"},"organization":{"uuid":"o-1"}}"#)
                .unwrap();
        assert_eq!(identity, AccountIdentity::new("a@b.c", Some("o-1".into())));
        assert!(parse_claude_profile(br#"{"account":{"email":""}}"#).is_none());
    }

    #[test]
    fn usage_without_any_window_is_unreadable() {
        assert_eq!(parse_claude_usage(b"{}", at(0.0)), Err(UsageApiError::Unreadable));
        assert_eq!(parse_codex_usage(br#"{"rate_limit":{}}"#, at(0.0)), Err(UsageApiError::Unreadable));
    }

    #[test]
    fn dates_are_read_from_iso_text_and_epoch_seconds_or_milliseconds() {
        assert_eq!(date(&Value::from(1_791_511_800_000_i64)), Some(at(1_791_511_800.0)));
        assert_eq!(date(&Value::from(1_791_511_800_i64)), Some(at(1_791_511_800.0)));
        assert_eq!(date(&Value::from("1970-01-01T00:01:00Z")), Some(at(60.0)));
        assert_eq!(date(&Value::from("")), None);
        assert_eq!(window_label(18_000.0), "5h");
        assert_eq!(window_label(604_800.0), "7d");
        assert_eq!(window_label(129_600.0), "36h");
    }

    #[test]
    fn antigravity_quota_summary_parses_gemini_and_third_party_pools() {
        let json = r#"{
          "groups": [
            {
              "displayName": "Gemini",
              "buckets": [
                {
                  "bucketId": "gemini-5h",
                  "window": "5h",
                  "remainingFraction": 0.72,
                  "resetTime": "2026-11-26T04:00:00Z"
                },
                {
                  "bucketId": "gemini-weekly",
                  "window": "weekly",
                  "remainingFraction": 0.84,
                  "resetTime": "2026-12-01T00:00:00Z"
                },
                {
                  "bucketId": "gemini-disabled",
                  "window": "5h",
                  "remainingFraction": 0.0,
                  "disabled": true
                }
              ]
            },
            {
              "displayName": "Claude & GPT",
              "buckets": [
                {
                  "bucketId": "3p-5h",
                  "window": "five_hour",
                  "remainingFraction": 1.0,
                  "resetTime": "2026-11-26T04:00:00Z"
                }
              ]
            }
          ]
        }"#;
        let now = at(1_795_560_000.0);
        let usage = parse_antigravity_quota_summary(json.as_bytes(), now).unwrap();

        assert_eq!(
            usage.windows.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            ["5h gemini", "7d gemini", "5h claude/gpt"]
        );
        assert!((usage.windows[0].used_fraction - 0.28).abs() < 1e-6);
        assert!((usage.windows[1].used_fraction - 0.16).abs() < 1e-6);
        assert!((usage.windows[2].used_fraction - 0.0).abs() < 1e-6);
    }

    #[test]
    fn antigravity_models_fallback_dedupes_families_and_skips_unmetered_when_metered_exists() {
        let json = r#"{
          "models": {
            "gemini-pro": {
              "modelProvider": "MODEL_PROVIDER_GOOGLE",
              "quotaInfo": { "remainingFraction": 0.6, "resetTime": "2026-11-26T04:00:00Z" }
            },
            "gemini-flash": {
              "modelProvider": "MODEL_PROVIDER_GOOGLE",
              "quotaInfo": { "remainingFraction": 0.9 }
            },
            "claude-sonnet": {
              "modelProvider": "MODEL_PROVIDER_ANTHROPIC",
              "quotaInfo": { "remainingFraction": 0.25, "resetTime": "2026-11-26T03:00:00Z" }
            }
          }
        }"#;
        let now = at(1_795_645_200.0);
        let usage = parse_antigravity_models_usage(json.as_bytes(), now).unwrap();

        assert_eq!(usage.windows.len(), 2);
        let gemini = usage.windows.iter().find(|w| w.label == "5h gemini").unwrap();
        assert!((gemini.used_fraction - 0.4).abs() < 1e-6);
        let third_party = usage.windows.iter().find(|w| w.label == "5h claude/gpt").unwrap();
        assert!((third_party.used_fraction - 0.75).abs() < 1e-6);
    }

    #[test]
    fn parses_refreshed_oauth_token_and_form_encodes_special_characters() {
        let parsed = parse_refreshed_token(
            br#"{"access_token":"new-a","refresh_token":"new-r","id_token":"new-id","expires_in":3600,"refresh_token_expires_in":86400,"scope":"user:profile user:inference"}"#,
        )
        .unwrap();
        assert_eq!(parsed.access_token, "new-a");
        assert_eq!(parsed.refresh_token.as_deref(), Some("new-r"));
        assert_eq!(parsed.id_token.as_deref(), Some("new-id"));
        assert_eq!(parsed.expires_in_seconds, Some(3600));
        assert_eq!(parsed.refresh_token_expires_in_seconds, Some(86400));
        assert_eq!(
            parsed.scopes.as_deref(),
            Some(["user:profile".to_owned(), "user:inference".to_owned()].as_slice())
        );
        assert_eq!(form_encode("a+b/c=d&e"), "a%2Bb%2Fc%3Dd%26e");
    }

    #[test]
    fn claude_requests_avoid_blocked_claude_code_user_agent_and_preserve_scopes() {
        let refresh_ua =
            claude_refresh_headers().into_iter().find(|(k, _)| *k == "User-Agent").map(|(_, v)| v).unwrap();
        let usage_ua =
            claude_headers("tok").into_iter().find(|(k, _)| *k == "User-Agent").map(|(_, v)| v).unwrap();
        assert!(!refresh_ua.starts_with("claude-code/"), "Cloudflare 429s claude-code/*: {refresh_ua}");
        assert!(!usage_ua.starts_with("claude-code/"));
        assert!(refresh_ua.starts_with("claude-cli/"));

        let body: Value = serde_json::from_slice(&claude_refresh_body(
            "rt-1",
            &["user:profile".to_owned(), "user:inference".to_owned()],
        ))
        .unwrap();
        assert_eq!(body["scope"], "user:profile user:inference");

        let body_no_scopes: Value = serde_json::from_slice(&claude_refresh_body("rt-1", &[])).unwrap();
        assert!(body_no_scopes.get("scope").is_none());
    }

    #[test]
    fn claude_usage_falls_back_to_limits_array_when_bucket_fields_are_null() {
        let json = r#"{
          "five_hour": null,
          "seven_day": null,
          "limits": [
            { "kind": "weekly_all", "percent": 14, "percent_precise": 14.5, "resets_at": "2026-12-16T16:00:00Z" }
          ]
        }"#;
        let usage = parse_claude_usage(json.as_bytes(), at(0.0)).unwrap();
        assert_eq!(usage.windows.len(), 1);
        assert_eq!(usage.windows[0].label, "7d");
        assert!((usage.windows[0].used_fraction - 0.145).abs() < 1e-6);
    }

    #[test]
    fn oauth_auth_rejection_detects_expired_and_revoked_refresh_tokens_without_flagging_transient_errors() {
        assert!(is_oauth_auth_rejected(
            400,
            br#"{"error_code":null,"error":"invalid_grant","error_description":"Refresh token expired"}"#,
        ));
        assert!(is_oauth_auth_rejected(400, br#"{"error":{"code":"refresh_token_reused"}}"#));
        assert!(is_oauth_auth_rejected(401, b""));
        assert!(!is_oauth_auth_rejected(400, br#"{"error":"invalid_request"}"#));
        assert!(!is_oauth_auth_rejected(500, br#"{"error":"invalid_grant"}"#));
    }

    #[test]
    fn antigravity_headers_include_account_track_and_cli_user_agent() {
        let default_headers = antigravity_headers("tok", None);
        assert!(default_headers.iter().any(|(k, v)| *k == "X-Aicode-Account-Track" && v == "consumer"));
        let ua = default_headers.iter().find(|(k, _)| *k == "User-Agent").map(|(_, v)| v.as_str()).unwrap();
        assert!(ua.starts_with("antigravity/cli/"));
        assert!(ua.contains("auth_method=consumer"));

        let biz_headers = antigravity_headers("tok", Some("business"));
        assert!(biz_headers.iter().any(|(k, v)| *k == "X-Aicode-Account-Track" && v == "business"));
        let biz_ua = biz_headers.iter().find(|(k, _)| *k == "User-Agent").map(|(_, v)| v.as_str()).unwrap();
        assert!(biz_ua.contains("auth_method=business"));
    }

    #[test]
    fn antigravity_quota_summary_reads_refresh_window_label_and_claude_bucket_ids() {
        let json = r#"{
          "groups": [
            {
              "displayName": "All Models",
              "buckets": [
                {
                  "bucketId": "gemini-weekly",
                  "refreshWindowLabel": "weekly",
                  "remainingFraction": 0.72,
                  "resetTime": "2026-12-30T15:59:45Z"
                },
                {
                  "bucketId": "claude-opus-5-5-high",
                  "refreshWindowLabel": "5h",
                  "remainingFraction": 0.9
                }
              ]
            }
          ]
        }"#;
        let now = at(1_798_488_000.0);
        let usage = parse_antigravity_quota_summary(json.as_bytes(), now).unwrap();
        assert_eq!(
            usage.windows.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            ["7d gemini", "5h claude/gpt"]
        );
        assert!((usage.windows[0].used_fraction - 0.28).abs() < 1e-6);
        assert!((usage.windows[1].used_fraction - 0.10).abs() < 1e-6);
    }

    #[test]
    fn claude_permission_and_subscription_status_parsers_detect_org_block_and_past_due() {
        let org_block = br#"{"type":"error","error":{"type":"permission_error","message":"OAuth authentication is currently not allowed for this organization.","details":{"error_code":"oauth_not_allowed_for_organization"}}}"#;
        assert_eq!(
            parse_claude_permission_error(org_block),
            Some((
                Some("oauth_not_allowed_for_organization".into()),
                "OAuth not allowed for organization".into()
            ))
        );
        let generic_perm = br#"{"error":{"type":"permission_error","message":"Workspace suspended"}}"#;
        assert_eq!(parse_claude_permission_error(generic_perm), Some((None, "Workspace suspended".into())));
        assert_eq!(parse_claude_permission_error(br#"{"error":{"type":"rate_limit_error"}}"#), None);

        let profile =
            br#"{"account":{"email":"backend@datora.de"},"organization":{"subscription_status":"past_due"}}"#;
        assert_eq!(parse_claude_subscription_status(profile).as_deref(), Some("past_due"));
        assert_eq!(parse_claude_subscription_status(br#"{"organization":{}}"#), None);
    }
}
