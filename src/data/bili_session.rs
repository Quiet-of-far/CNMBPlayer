//! Bilibili credentials are independent of the NetEase session and configuration.
use super::{assets, atomic_file};
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct BiliSession {
    pub cookies: BTreeMap<String, String>,
    pub nickname: String,
    pub uid: u64,
}
impl std::fmt::Debug for BiliSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BiliSession { credentials: [redacted] }")
    }
}
impl BiliSession {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.uid > 0, "Invalid Bilibili account ID");
        for required in ["SESSDATA", "bili_jct", "DedeUserID"] {
            ensure!(
                self.cookies.get(required).is_some_and(|s| !s.is_empty()),
                "Incomplete Bilibili login credentials"
            );
        }
        ensure!(
            self.cookies["DedeUserID"].parse::<u64>().ok() == Some(self.uid),
            "Bilibili account ID mismatch"
        );
        ensure!(
            self.cookies
                .iter()
                .all(|(k, v)| allowed_cookie(k) && safe_cookie_value(v)),
            "Invalid Bilibili cookie"
        );
        Ok(())
    }
    pub fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }
}
pub(crate) fn allowed_cookie(key: &str) -> bool {
    matches!(
        key,
        "SESSDATA"
            | "bili_jct"
            | "DedeUserID"
            | "DedeUserID__ckMd5"
            | "sid"
            | "buvid3"
            | "buvid4"
            | "buvid_fp"
            | "buvid_fp_plain"
            | "b_nut"
            | "b_lsid"
    )
}
pub(crate) fn safe_cookie_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 8192
        && value
            .bytes()
            .all(|b| b > 0x20 && b < 0x7f && b != b';' && b != b',')
}
pub fn path() -> PathBuf {
    assets::resolve_asset_path(Path::new("auth/bilibili.toml"))
}
pub fn load() -> Result<Option<BiliSession>> {
    load_from(&path())
}
pub(super) fn load_from(path: &Path) -> Result<Option<BiliSession>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(anyhow!(
                "Cannot read Bilibili session; original file preserved"
            ));
        }
    };
    // Do not include the TOML parser's source excerpt: it may contain cookies.
    let session: BiliSession = toml::from_str(&raw)
        .map_err(|_| anyhow!("Invalid Bilibili session; original file preserved"))?;
    session.validate()?;
    Ok(Some(session))
}
pub fn save_to(path: &Path, session: &BiliSession) -> Result<()> {
    session.validate()?;
    let raw = toml::to_string(session).map_err(|_| anyhow!("Cannot serialize Bilibili session"))?;
    atomic_file::write_atomic_with_mode(path, raw.as_bytes(), Some(0o600))
        .map_err(|_| anyhow!("Cannot save Bilibili session"))
}
pub fn clear_at(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(anyhow!("Cannot clear Bilibili session")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_roundtrip_permissions_and_corruption_preserve_secrets() {
        let root =
            std::env::temp_dir().join(format!("cnmplayer-bili-session-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("bilibili.toml");
        let session = BiliSession {
            cookies: BTreeMap::from([
                ("SESSDATA".into(), "synthetic-secret".into()),
                ("bili_jct".into(), "csrf".into()),
                ("DedeUserID".into(), "7".into()),
            ]),
            nickname: "User".into(),
            uid: 7,
        };
        assert!(load_from(&path).unwrap().is_none());
        save_to(&path, &session).unwrap();
        assert_eq!(
            load_from(&path).unwrap().unwrap().cookie_header(),
            session.cookie_header()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let invalid = "cookies = { SESSDATA = 'synthetic-secret'\n";
        std::fs::write(&path, invalid).unwrap();
        let err = load_from(&path).err().unwrap().to_string();
        assert!(!err.contains("synthetic-secret"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
        clear_at(&path).unwrap();
        assert!(load_from(&path).unwrap().is_none());
        std::fs::remove_dir(root).unwrap();
    }
}
