//! Bilibili API with optional QR login, adapted from bili-music's guest_playurl and WBI modules.
//! Account cookies are scoped to Bilibili API requests; stream URLs are never persisted.
use anyhow::{Result, anyhow, bail, ensure};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
mod collections;
pub(crate) use collections::{CollectionLink, CollectionLoad, CollectionRef, collection_link};

pub(crate) struct VideoDetails {
    pub tracks: Vec<BiliTrack>,
    pub start: usize,
    pub collection: Option<CollectionRef>,
}

pub(crate) const REFERER: &str = "https://www.bilibili.com/";
const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum BiliQuality {
    #[default]
    #[serde(rename = "highest")]
    Highest,
    #[serde(rename = "192k")]
    Aac192,
    #[serde(rename = "132k")]
    Aac132,
    #[serde(rename = "64k")]
    Aac64,
}
impl BiliQuality {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Highest => "highest",
            Self::Aac192 => "192k",
            Self::Aac132 => "132k",
            Self::Aac64 => "64k",
        }
    }
    pub(crate) fn cycle(self, delta: i32) -> Self {
        let all = [Self::Highest, Self::Aac192, Self::Aac132, Self::Aac64];
        let i = all.iter().position(|v| *v == self).unwrap_or(0) as i32;
        all[(i + delta).rem_euclid(4) as usize]
    }
    fn candidates(self) -> [u64; 3] {
        match self {
            Self::Highest | Self::Aac192 => [30280, 30232, 30216],
            Self::Aac132 => [30232, 30216, 30280],
            Self::Aac64 => [30216, 30232, 30280],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BiliTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_url: Option<String>,
    pub duration_ms: i64,
}
impl BiliTrack {
    pub(crate) fn playlist(&self) -> super::tracks::PlaylistTrack {
        super::tracks::PlaylistTrack {
            kind: super::tracks::PlaylistTrackKind::Song,
            id: Some(self.id.clone()),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            cover_url: self.cover_url.clone(),
            duration_ms: self.duration_ms,
            duration: super::tracks::format_duration(self.duration_ms),
        }
    }
}

pub(crate) fn is_bili(id: &str) -> bool {
    id.starts_with("bili:")
}
pub(crate) fn parse_id(id: &str) -> Result<(&str, u64)> {
    let mut parts = id.split(':');
    ensure!(parts.next() == Some("bili"), "Invalid Bilibili track");
    let bv = parts.next().ok_or_else(|| anyhow!("Missing BV ID"))?;
    ensure!(valid_bv(bv), "Invalid BV ID");
    let cid = parts
        .next()
        .ok_or_else(|| anyhow!("Missing CID"))?
        .parse::<u64>()?;
    ensure!(cid > 0 && parts.next().is_none(), "Invalid CID");
    Ok((bv, cid))
}
fn valid_bv(s: &str) -> bool {
    s.len() == 12 && s.starts_with("BV1") && s.bytes().all(|b| b.is_ascii_alphanumeric())
}
fn valid_av(s: &str) -> bool {
    s.len() > 2 && s[..2].eq_ignore_ascii_case("av") && s[2..].bytes().all(|b| b.is_ascii_digit())
}

/// Only recognized video identifiers/hosts divert an ordinary NetEase search.
pub(crate) fn is_video_input(raw: &str) -> bool {
    let raw = raw.trim().trim_end_matches('/');
    valid_bv(raw) || (raw.is_ascii() && valid_av(raw)) || video_url(raw).is_some()
}
fn video_url(raw: &str) -> Option<url::Url> {
    let text = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let url = url::Url::parse(&text).ok()?;
    matches!(
        url.host_str()?,
        "b23.tv" | "www.bilibili.com" | "bilibili.com" | "m.bilibili.com"
    )
    .then_some(url)
}
pub(crate) fn is_audio_url(raw: &str) -> bool {
    url::Url::parse(raw).ok().is_some_and(|u| {
        let host = u.host_str().unwrap_or_default();
        u.scheme() == "https"
            && (host == "bilivideo.com"
                || host.ends_with(".bilivideo.com")
                || host == "bilivideo.cn"
                || host.ends_with(".bilivideo.cn")
                || host == "upos-hz-mirrorakam.akamaized.net")
    })
}

#[derive(Default)]
struct GuestCache {
    cookie: Option<String>,
    wbi: Option<(String, Instant, String)>,
}
#[derive(Clone)]
pub(crate) struct BiliClient {
    http: cyper::Client,
    cache: Arc<Mutex<GuestCache>>,
    pub(super) auth: super::bili_auth::AuthStore,
}
impl BiliClient {
    pub(crate) fn new() -> Result<Self> {
        let mut headers = http::HeaderMap::new();
        headers.insert(http::header::USER_AGENT, http::HeaderValue::from_static(UA));
        headers.insert(
            http::header::REFERER,
            http::HeaderValue::from_static(REFERER),
        );
        Ok(Self {
            http: cyper::Client::builder()
                .default_headers(headers)
                .cookie_store(false)
                .redirect(cyper::redirect::Policy::none())
                .build()?,
            cache: Default::default(),
            auth: Default::default(),
        })
    }
    pub(crate) fn http(&self) -> &cyper::Client {
        &self.http
    }
    async fn json(&self, path: &str, cookie: Option<&str>) -> Result<Value> {
        let result = compio::time::timeout(Duration::from_secs(15), async {
            let mut request = self
                .http
                .get(path)?
                .header("User-Agent", UA)?
                .header("Referer", REFERER)?;
            if let Some(cookie) = cookie {
                request = request.header("Cookie", cookie)?;
            }
            let response = request
                .send()
                .await
                .map_err(|_| anyhow!("Bilibili network request failed"))?;
            ensure!(
                response.status().is_success(),
                "Bilibili HTTP {}",
                response.status()
            );
            response
                .json::<Value>()
                .await
                .map_err(|_| anyhow!("Invalid Bilibili response"))
        })
        .await
        .map_err(|_| anyhow!("Bilibili request timed out"))??;
        Ok(result)
    }
    async fn identity(&self) -> Result<String> {
        if let Some(session) = self.auth.snapshot().1 {
            return Ok(session.cookie_header());
        }
        if let Some(cookie) = self.cache.lock().cookie.clone() {
            return Ok(cookie);
        }
        let mut issued = BTreeMap::new();
        let home = async {
            self.http
                .get(REFERER)?
                .send()
                .await
                .map_err(anyhow::Error::from)
        };
        if let Ok(Ok(response)) = compio::time::timeout(Duration::from_secs(10), home).await {
            for header in response.headers().get_all(http::header::SET_COOKIE) {
                if let Ok(value) = header.to_str()
                    && let Some((name, value)) =
                        value.split(';').next().and_then(|s| s.split_once('='))
                    && matches!(name, "buvid3" | "buvid4" | "b_nut")
                {
                    issued.insert(name.to_string(), value.to_string());
                }
            }
        }
        let existing = issued
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        let spi = self
            .json(
                "https://api.bilibili.com/x/frontend/finger/spi",
                Some(&existing),
            )
            .await?;
        check_code(&spi)?;
        let a = spi
            .pointer("/data/b_3")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("Bilibili guest identity unavailable"))?;
        let b = spi
            .pointer("/data/b_4")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("Bilibili guest identity unavailable"))?;
        ensure!(
            !a.contains([';', '\r', '\n']) && !b.contains([';', '\r', '\n']),
            "Invalid guest identity"
        );
        issued.entry("buvid3".into()).or_insert_with(|| a.into());
        issued.entry("buvid4".into()).or_insert_with(|| b.into());
        issued
            .entry("b_nut".into())
            .or_insert_with(|| now().to_string());
        let cookie = issued
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        self.cache.lock().cookie = Some(cookie.clone());
        Ok(cookie)
    }
    async fn key(&self, cookie: &str) -> Result<String> {
        if let Some((key, time, identity)) = &self.cache.lock().wbi
            && identity == cookie
            && time.elapsed() < Duration::from_secs(3600)
        {
            return Ok(key.clone());
        }
        let nav = self
            .json("https://api.bilibili.com/x/web-interface/nav", Some(cookie))
            .await?;
        let mut raw = String::new();
        for field in ["img_url", "sub_url"] {
            let value = nav
                .pointer(&format!("/data/wbi_img/{field}"))
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Bilibili WBI keys unavailable"))?;
            raw.push_str(
                value
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .split('.')
                    .next()
                    .unwrap_or_default(),
            );
        }
        let key = mixin(&raw)?;
        self.cache.lock().wbi = Some((key.clone(), Instant::now(), cookie.into()));
        Ok(key)
    }
    async fn api(&self, path: &str, params: BTreeMap<String, String>) -> Result<Value> {
        self.api_at(&format!("https://api.bilibili.com{path}"), params)
            .await
    }
    async fn api_at(&self, endpoint: &str, params: BTreeMap<String, String>) -> Result<Value> {
        let (generation, account) = self.auth.snapshot();
        let mut cookie = match &account {
            Some(session) => session.cookie_header(),
            None => self.identity().await?,
        };
        for attempt in 0..3 {
            let key = self.key(&cookie).await?;
            let query = sign(params.clone(), &key, now());
            let value = self
                .json(&format!("{endpoint}?{query}"), Some(&cookie))
                .await?;
            if account.is_some() && value["code"].as_i64() == Some(-101) {
                if self.auth.expire(generation) {
                    cookie = self.identity().await?;
                    continue;
                }
                bail!("Bilibili account changed; retry request");
            }
            let message = value["message"].as_str().unwrap_or_default();
            let stale = message.to_ascii_lowercase().contains("wbi")
                || message.contains("签名")
                || value.pointer("/data/v_voucher").is_some();
            if attempt == 0 && stale {
                self.cache.lock().wbi = None;
                continue;
            }
            ensure!(!stale, "Bilibili verification required; retry later");
            check_code(&value)?;
            ensure!(value["data"].is_object(), "Bilibili response has no data");
            return Ok(value["data"].clone());
        }
        bail!("Bilibili WBI verification failed")
    }
    pub(crate) async fn video(&self, raw: &str) -> Result<Vec<BiliTrack>> {
        Ok(self.video_with_start(raw).await?.0)
    }
    pub(crate) async fn video_with_start(&self, raw: &str) -> Result<(Vec<BiliTrack>, usize)> {
        let details = self.video_details(raw).await?;
        Ok((details.tracks, details.start))
    }
    pub(crate) async fn resolve_input(&self, raw: &str) -> Result<String> {
        let Some(url) = video_url(raw) else {
            return Ok(raw.to_string());
        };
        if url.host_str() != Some("b23.tv") {
            return Ok(raw.to_string());
        }
        let response =
            compio::time::timeout(Duration::from_secs(15), self.http.get(url.as_str())?.send())
                .await
                .map_err(|_| anyhow!("Bilibili short link timed out"))?
                .map_err(|_| anyhow!("Bilibili short link failed"))?;
        let target = response
            .headers()
            .get("location")
            .and_then(|h| h.to_str().ok())
            .ok_or_else(|| anyhow!("Bilibili short link has no target"))?;
        ensure!(
            collection_link(target).is_some()
                || video_url(target).is_some_and(|u| u.host_str() != Some("b23.tv")),
            "Invalid Bilibili short link target"
        );
        Ok(target.to_string())
    }
    pub(crate) async fn video_details(&self, raw: &str) -> Result<VideoDetails> {
        let mut raw = self
            .resolve_input(raw)
            .await?
            .trim()
            .trim_end_matches('/')
            .to_string();
        let mut page = None;
        if let Some(url) = video_url(&raw) {
            page = url
                .query_pairs()
                .find(|(k, _)| k == "p")
                .and_then(|(_, v)| v.parse::<u64>().ok());
            raw = url
                .path_segments()
                .and_then(|mut s| s.find(|s| valid_bv(s) || (s.is_ascii() && valid_av(s))))
                .ok_or_else(|| anyhow!("Video link has no BV/AV ID"))?
                .to_string();
        }
        let mut params = BTreeMap::new();
        if valid_bv(&raw) {
            params.insert("bvid".into(), raw);
        } else if raw.is_ascii() && valid_av(&raw) {
            params.insert("aid".into(), raw[2..].into());
        } else {
            bail!("Invalid BV/AV ID");
        }
        let data = self.api("/x/web-interface/wbi/view", params).await?;
        let bv = data["bvid"]
            .as_str()
            .filter(|s| valid_bv(s))
            .ok_or_else(|| anyhow!("Missing BV ID"))?;
        let pages = data["pages"]
            .as_array()
            .ok_or_else(|| anyhow!("Video has no parts"))?;
        let mut tracks = Vec::new();
        for p in pages {
            let cid = p["cid"]
                .as_u64()
                .filter(|v| *v > 0)
                .ok_or_else(|| anyhow!("Invalid video CID"))?;
            tracks.push(BiliTrack {
                id: format!("bili:{bv}:{cid}"),
                title: if pages.len() > 1 {
                    format!(
                        "P{} · {}",
                        p["page"].as_u64().unwrap_or(1),
                        p["part"].as_str().unwrap_or_default()
                    )
                } else {
                    data["title"].as_str().unwrap_or_default().into()
                },
                artist: data
                    .pointer("/owner/name")
                    .and_then(Value::as_str)
                    .unwrap_or("Bilibili")
                    .into(),
                album: data["title"].as_str().unwrap_or_default().into(),
                cover_url: data["pic"].as_str().map(str::to_string),
                duration_ms: p["duration"]
                    .as_i64()
                    .unwrap_or_default()
                    .saturating_mul(1000),
            });
        }
        if let Some(page) = page {
            ensure!(
                page > 0 && page <= tracks.len() as u64,
                "Video part does not exist"
            );
        }
        ensure!(!tracks.is_empty(), "Video has no audio parts");
        Ok(VideoDetails {
            tracks,
            start: page.unwrap_or(1) as usize - 1,
            collection: collections::collection_summary(&data),
        })
    }
    pub(crate) async fn search(
        &self,
        keyword: &str,
        page: usize,
    ) -> Result<(Vec<BiliTrack>, bool)> {
        ensure!(
            !keyword.trim().is_empty() && keyword.chars().count() <= 100,
            "Bilibili search requires 1–100 characters"
        );
        ensure!(page > 0, "Invalid Bilibili search page");
        let params = BTreeMap::from([
            ("search_type".into(), "video".into()),
            ("keyword".into(), keyword.into()),
            ("page".into(), page.to_string()),
            ("duration".into(), "0".into()),
            ("order".into(), "totalrank".into()),
            ("tids".into(), "0".into()),
        ]);
        let data = self.api("/x/web-interface/wbi/search/type", params).await?;
        let tracks = data["result"]
            .as_array()
            .ok_or_else(|| anyhow!("Bilibili search response has no result list"))?
            .iter()
            .filter_map(|v| {
                let bv = v["bvid"].as_str().filter(|s| valid_bv(s))?;
                let title = plain_title(v["title"].as_str()?);
                let duration_ms = v["duration"]
                    .as_str()
                    .unwrap_or_default()
                    .split(':')
                    .fold(0_i64, |acc, v| {
                        acc.saturating_mul(60)
                            .saturating_add(v.parse::<i64>().unwrap_or(0))
                    })
                    .saturating_mul(1000);
                Some(BiliTrack {
                    id: format!("bili-video:{bv}"),
                    title: title.clone(),
                    artist: v["author"].as_str().unwrap_or("Bilibili").into(),
                    album: title,
                    cover_url: v["pic"].as_str().map(|s| {
                        if s.starts_with("//") {
                            format!("https:{s}")
                        } else {
                            s.into()
                        }
                    }),
                    duration_ms,
                })
            })
            .collect();
        Ok((
            tracks,
            page < data["numPages"].as_u64().unwrap_or(1) as usize,
        ))
    }
    pub(crate) async fn resolve(&self, id: &str, quality: BiliQuality) -> Result<String> {
        let (bv, cid) = parse_id(id)?;
        let params = BTreeMap::from([
            ("bvid".into(), bv.into()),
            ("cid".into(), cid.to_string()),
            ("fnval".into(), "4048".into()),
            ("fnver".into(), "0".into()),
            ("fourk".into(), "1".into()),
        ]);
        let data = self.api("/x/player/wbi/playurl", params).await?;
        let tracks = data
            .pointer("/dash/audio")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("Bilibili guest audio unavailable"))?;
        let audio = quality
            .candidates()
            .iter()
            .find_map(|id| tracks.iter().find(|t| t["id"].as_u64() == Some(*id)))
            .ok_or_else(|| anyhow!("Bilibili AAC track unavailable"))?;
        let mut urls = Vec::new();
        for key in ["baseUrl", "base_url"] {
            if let Some(s) = audio[key].as_str() {
                urls.push(s);
            }
        }
        for key in ["backupUrl", "backup_url"] {
            urls.extend(
                audio[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            );
        }
        urls.sort_by_key(|u| u.contains("mcdn"));
        for url in urls.into_iter().filter(|u| is_audio_url(u)) {
            let probe = async {
                self.http
                    .get(url)?
                    .header("Referer", REFERER)?
                    .header("User-Agent", UA)?
                    .header("Range", "bytes=0-4095")?
                    .send()
                    .await
                    .map_err(anyhow::Error::from)
            };
            if let Ok(Ok(response)) = compio::time::timeout(Duration::from_secs(3), probe).await
                && response.status().is_success()
            {
                return Ok(url.to_string());
            }
        }
        bail!("Bilibili audio CDN unavailable")
    }
    pub(crate) async fn replacement(
        &self,
        title: &str,
        artist: &str,
        duration_ms: i64,
        quality: BiliQuality,
    ) -> Result<String> {
        let (mut candidates, _) = self.search(&format!("{title} {artist}"), 1).await?;
        candidates.retain(|t| match_score(title, duration_ms, t).is_some());
        candidates
            .sort_by_key(|t| std::cmp::Reverse(match_score(title, duration_ms, t).unwrap_or(0)));
        for video in candidates.into_iter().take(3) {
            let bv = video.id.trim_start_matches("bili-video:");
            if let Ok(parts) = self.video(bv).await
                && parts.len() == 1
                && let Ok(url) = self.resolve(&parts[0].id, quality).await
            {
                return Ok(url);
            }
        }
        bail!("No matching Bilibili audio found")
    }
}
fn match_score(title: &str, duration: i64, candidate: &BiliTrack) -> Option<i64> {
    let normalize = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let needle = normalize(title);
    if needle.is_empty() || !normalize(&candidate.title).contains(&needle) {
        return None;
    }
    let difference = (candidate.duration_ms - duration).abs();
    if duration > 0 && difference > (duration / 5).max(15000) {
        return None;
    }
    Some(1_000_000 - difference)
}
#[derive(Debug)]
pub(super) struct BiliApiError(pub i64);
impl std::fmt::Display for BiliApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bilibili API error {}", self.0)
    }
}
impl std::error::Error for BiliApiError {}
fn check_code(v: &Value) -> Result<()> {
    let code = v["code"]
        .as_i64()
        .ok_or_else(|| anyhow!("Invalid Bilibili API envelope"))?;
    if code != 0 {
        return Err(BiliApiError(code).into());
    }
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn plain_title(raw: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in raw.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}
fn mixin(raw: &str) -> Result<String> {
    const TABLE: [usize; 64] = [
        46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19,
        29, 28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4,
        22, 25, 54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
    ];
    ensure!(raw.len() >= 64 && raw.is_ascii(), "Invalid WBI key");
    Ok(TABLE[..32]
        .iter()
        .map(|i| raw.as_bytes()[*i] as char)
        .collect())
}
fn sign(mut params: BTreeMap<String, String>, key: &str, timestamp: u64) -> String {
    params.insert("wts".into(), timestamp.to_string());
    let encode = |s: &str| {
        s.bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect::<String>()
    };
    let query = params
        .into_iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                encode(&k),
                encode(
                    &v.chars()
                        .filter(|c| !"!'()*".contains(*c))
                        .collect::<String>()
                )
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    format!("{query}&w_rid={:x}", md5::compute(format!("{query}{key}")))
}

#[cfg(test)]
mod tests;
