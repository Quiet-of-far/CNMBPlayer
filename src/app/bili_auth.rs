//! QR protocol adapted from NeriPlayer's BiliQrLoginClient (GPL-3.0-or-later).
//! Auth state is shared by all API clones, but never attached to the CDN client.
use crate::data::bili_session::{self, BiliSession, allowed_cookie, safe_cookie_value};
use anyhow::{Result, anyhow, bail, ensure};
use parking_lot::Mutex;
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

#[derive(Default)]
struct AuthState {
    generation: u64,
    operation: u64,
    session: Option<BiliSession>,
    expired: bool,
}
#[derive(Clone, Default)]
pub(super) struct AuthStore(Arc<Mutex<AuthState>>);
impl AuthStore {
    pub(super) fn snapshot(&self) -> (u64, Option<BiliSession>) {
        let state = self.0.lock();
        (state.generation, state.session.clone())
    }
    pub(super) fn restore(&self, session: BiliSession) {
        let mut state = self.0.lock();
        state.generation = state.generation.wrapping_add(1);
        state.session = Some(session);
    }
    pub(super) fn begin_operation(&self) -> u64 {
        let mut state = self.0.lock();
        state.operation = state.operation.wrapping_add(1);
        state.operation
    }
    pub(super) fn expire(&self, generation: u64) -> bool {
        let mut state = self.0.lock();
        if state.generation != generation || state.session.is_none() {
            return false;
        }
        state.generation = state.generation.wrapping_add(1);
        state.session = None;
        state.expired = true;
        true
    }
    pub(super) fn update_profile(&self, generation: u64, nickname: String) {
        let mut state = self.0.lock();
        if state.generation == generation
            && let Some(session) = state.session.as_mut()
        {
            session.nickname = nickname;
        }
    }
    pub(super) fn take_expired(&self) -> Option<u64> {
        let mut state = self.0.lock();
        std::mem::take(&mut state.expired).then_some(state.generation)
    }
    // Serialize credential writes with logout, cancellation and account replacement.
    pub(super) fn commit(
        &self,
        path: PathBuf,
        session: BiliSession,
        operation: u64,
    ) -> Result<bool> {
        let mut state = self.0.lock();
        if state.operation != operation {
            return Ok(false);
        }
        bili_session::save_to(&path, &session)?;
        state.generation = state.generation.wrapping_add(1);
        state.session = Some(session);
        state.expired = false;
        Ok(true)
    }
    pub(super) fn logout(&self, path: PathBuf, operation: u64) -> Result<bool> {
        let mut state = self.0.lock();
        if state.operation != operation {
            return Ok(false);
        }
        bili_session::clear_at(&path)?;
        state.generation = state.generation.wrapping_add(1);
        state.session = None;
        state.expired = false;
        Ok(true)
    }
    pub(super) fn clear_expired(&self, path: PathBuf, generation: u64) -> Result<()> {
        let state = self.0.lock();
        if state.generation == generation && state.session.is_none() {
            bili_session::clear_at(&path)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct QrSession {
    pub key: String,
    pub url: String,
    pub cookies: BTreeMap<String, String>,
}
#[derive(Clone)]
pub(super) enum QrStatus {
    Waiting,
    Scanned,
    Expired,
    Confirmed(BiliSession),
}
#[derive(Clone)]
pub(super) enum AccountStatus {
    Valid(BiliSession),
    Expired,
}

impl super::bili::BiliClient {
    async fn auth_request(
        &self,
        url: &str,
        cookies: &mut BTreeMap<String, String>,
    ) -> Result<Value> {
        compio::time::timeout(Duration::from_secs(15), async {
            let cookie = cookies
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; ");
            let mut req = self
                .http()
                .get(url)?
                .header("Referer", "https://passport.bilibili.com/login")?
                .header("Accept", "application/json, text/plain, */*")?
                .header("Accept-Language", "zh-CN,zh;q=0.9")?
                .header("Cache-Control", "no-cache")?;
            if !cookie.is_empty() {
                req = req.header("Cookie", &cookie)?;
            }
            let response = req
                .send()
                .await
                .map_err(|_| anyhow!("Bilibili login network request failed"))?;
            ensure!(
                response.status().is_success(),
                "Bilibili login HTTP {}",
                response.status()
            );
            collect_cookies(response.headers(), cookies);
            response
                .json::<Value>()
                .await
                .map_err(|_| anyhow!("Invalid Bilibili login response"))
        })
        .await
        .map_err(|_| anyhow!("Bilibili login request timed out"))?
    }
    pub(super) async fn create_qr(&self) -> Result<QrSession> {
        self.create_qr_at("https://passport.bilibili.com/x/passport-login/web/qrcode/generate")
            .await
    }
    async fn create_qr_at(&self, endpoint: &str) -> Result<QrSession> {
        let mut cookies = BTreeMap::new();
        let value = self.auth_request(endpoint, &mut cookies).await?;
        ensure!(
            value["code"].as_i64() == Some(0),
            "Bilibili QR generation failed"
        );
        let key = value
            .pointer("/data/qrcode_key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 1024)
            .ok_or_else(|| anyhow!("Bilibili QR key missing"))?;
        let url = value
            .pointer("/data/url")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Bilibili QR URL missing"))?;
        let parsed = url::Url::parse(url).map_err(|_| anyhow!("Invalid Bilibili QR URL"))?;
        ensure!(
            parsed.scheme() == "https"
                && matches!(
                    parsed.host_str(),
                    Some("passport.bilibili.com" | "account.bilibili.com" | "www.bilibili.com")
                ),
            "Invalid Bilibili QR URL"
        );
        Ok(QrSession {
            key: key.into(),
            url: url.into(),
            cookies,
        })
    }
    pub(super) async fn poll_qr(&self, qr: &mut QrSession) -> Result<QrStatus> {
        self.poll_qr_at(
            qr,
            "https://passport.bilibili.com/x/passport-login/web/qrcode/poll",
        )
        .await
    }
    async fn poll_qr_at(&self, qr: &mut QrSession, endpoint: &str) -> Result<QrStatus> {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("qrcode_key", &qr.key)
            .finish();
        let value = self
            .auth_request(&format!("{endpoint}?{query}"), &mut qr.cookies)
            .await?;
        parse_poll(&value, &qr.cookies)
    }
    pub(super) async fn check_account(&self, session: BiliSession) -> Result<AccountStatus> {
        self.check_account_at(session, "https://api.bilibili.com/x/web-interface/nav")
            .await
    }
    async fn check_account_at(
        &self,
        mut session: BiliSession,
        endpoint: &str,
    ) -> Result<AccountStatus> {
        let value = self.auth_request(endpoint, &mut session.cookies).await?;
        if value["code"].as_i64() == Some(-101)
            || (value["code"].as_i64() == Some(0)
                && value.pointer("/data/isLogin").and_then(Value::as_bool) == Some(false))
        {
            return Ok(AccountStatus::Expired);
        }
        ensure!(
            value["code"].as_i64() == Some(0)
                && value.pointer("/data/isLogin").and_then(Value::as_bool) == Some(true),
            "Bilibili account verification failed"
        );
        session.uid = value
            .pointer("/data/mid")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Bilibili account ID missing"))?;
        session.nickname = value
            .pointer("/data/uname")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Bilibili nickname missing"))?
            .into();
        session.validate()?;
        Ok(AccountStatus::Valid(session))
    }
}
fn collect_cookies(headers: &http::HeaderMap, cookies: &mut BTreeMap<String, String>) {
    for header in headers.get_all(http::header::SET_COOKIE) {
        let Ok(raw) = header.to_str() else {
            continue;
        };
        let mut parts = raw.split(';').map(str::trim);
        let Some((key, value)) = parts.next().and_then(|s| s.split_once('=')) else {
            continue;
        };
        if !allowed_cookie(key) {
            continue;
        }
        let removed = value.is_empty()
            || parts.any(|p| {
                p.eq_ignore_ascii_case("max-age=0")
                    || p.to_ascii_lowercase()
                        .starts_with("expires=thu, 01 jan 1970")
            });
        if removed {
            cookies.remove(key);
        } else if safe_cookie_value(value) {
            cookies.insert(key.into(), value.into());
        }
    }
}
fn parse_poll(value: &Value, cookies: &BTreeMap<String, String>) -> Result<QrStatus> {
    ensure!(value["code"].as_i64() == Some(0), "Bilibili QR poll failed");
    match value.pointer("/data/code").and_then(Value::as_i64) {
        Some(86101) => Ok(QrStatus::Waiting),
        Some(86090) => Ok(QrStatus::Scanned),
        Some(86038) => Ok(QrStatus::Expired),
        Some(0) => {
            let uid = cookies
                .get("DedeUserID")
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| anyhow!("Incomplete Bilibili login credentials"))?;
            let session = BiliSession {
                cookies: cookies.clone(),
                uid,
                nickname: String::new(),
            };
            session.validate()?;
            Ok(QrStatus::Confirmed(session))
        }
        _ => bail!("Unknown Bilibili QR status"),
    }
}

#[cfg(test)]
mod tests;
