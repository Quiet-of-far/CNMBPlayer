use super::bili_auth::{AccountStatus, QrSession, QrStatus};
use super::owned_task::{SharedTask, peek_shared_future, spawn_shared};
use super::{App, Overlay, Page};
use crate::data::bili_session;
use crossterm::event::{KeyCode, KeyEvent};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum LoginPhase {
    #[default]
    Idle,
    Creating,
    Waiting,
    Scanned,
    Expired,
    Saving,
    LoggingOut,
}
#[derive(Clone)]
enum LoginResult {
    Created(QrSession),
    Polled(QrSession, QrStatus),
    Confirmed(AccountStatus),
    Committed(bool),
    LoggedOut(bool),
}
#[derive(Default)]
pub(crate) struct BiliLogin {
    pub(crate) phase: LoginPhase,
    pub(crate) status: String,
    pub(crate) qr_text: Option<String>,
    pub(crate) selected: usize,
    qr: Option<QrSession>,
    task: Option<SharedTask<Result<LoginResult, String>>>,
    health: Option<SharedTask<(u64, Result<AccountStatus, String>)>>,
    maintenance: Option<SharedTask<Result<(), String>>>,
    operation: u64,
    pub(super) restore_memory: bool,
    next_poll: Option<Instant>,
}
impl App {
    pub(crate) fn bili_account_name(&self) -> Option<String> {
        self.api.bili.auth.snapshot().1.map(|s| s.nickname)
    }
    pub(super) fn open_bili_account(&mut self) {
        self.close_overlay();
        self.overlay = Some(Overlay::BiliAccount);
        self.bili_login.selected = 0;
        if self.bili_account_name().is_some() {
            self.start_bili_account_check();
        } else {
            self.begin_bili_qr();
        }
    }
    pub(super) fn start_bili_account_check(&mut self) {
        let (generation, Some(session)) = self.api.bili.auth.snapshot() else {
            return;
        };
        if self.bili_login.health.is_some() {
            return;
        }
        let client = self.api.bili.clone();
        self.bili_login.health = Some(spawn_shared(
            Box::pin(async move {
                Some((
                    generation,
                    client
                        .check_account(session)
                        .await
                        .map_err(|e| e.to_string()),
                ))
            }),
            self.wake.clone(),
        ));
    }
    fn begin_bili_qr(&mut self) {
        self.cancel_bili_qr();
        self.bili_login.phase = LoginPhase::Creating;
        self.bili_login.status = self
            .lang_text("正在获取二维码…", "Creating QR code…")
            .into();
        let client = self.api.bili.clone();
        self.bili_login.task = Some(spawn_shared(
            Box::pin(async move {
                Some(
                    client
                        .create_qr()
                        .await
                        .map(LoginResult::Created)
                        .map_err(|e| e.to_string()),
                )
            }),
            self.wake.clone(),
        ));
    }
    pub(super) fn cancel_bili_qr(&mut self) {
        self.bili_login.operation = self.api.bili.auth.begin_operation();
        self.bili_login.task = None;
        self.bili_login.qr = None;
        self.bili_login.qr_text = None;
        self.bili_login.next_poll = None;
        self.bili_login.phase = LoginPhase::Idle;
    }
    fn begin_bili_logout(&mut self) {
        self.cancel_bili_qr();
        let store = self.api.bili.auth.clone();
        let operation = self.bili_login.operation;
        self.bili_login.phase = LoginPhase::LoggingOut;
        self.bili_login.status = self
            .lang_text("正在退出B站账号…", "Signing out of Bilibili…")
            .into();
        self.bili_login.task = Some(spawn_shared(
            Box::pin(async move {
                let result = compio::runtime::spawn_blocking(move || {
                    store.logout(bili_session::path(), operation)
                })
                .await;
                Some(
                    result
                        .map_err(|_| "Bilibili logout task failed".to_string())
                        .and_then(|r| r.map(LoginResult::LoggedOut).map_err(|e| e.to_string())),
                )
            }),
            self.wake.clone(),
        ));
    }
    pub(super) fn handle_bili_account_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                let on_login_page = self.page == Page::Login;
                self.close_overlay();
                if !on_login_page {
                    self.overlay = Some(Overlay::Settings);
                }
            }
            KeyCode::F(5) | KeyCode::Char('r' | 'R') => {
                if !matches!(
                    self.bili_login.phase,
                    LoginPhase::Saving | LoginPhase::LoggingOut
                ) {
                    self.begin_bili_qr();
                }
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab => {
                self.bili_login.selected ^= 1
            }
            KeyCode::Enter => self.activate_bili_account_action(self.bili_login.selected),
            _ => {}
        }
    }
    pub(super) fn activate_bili_account_action(&mut self, index: usize) {
        if matches!(
            self.bili_login.phase,
            LoginPhase::Saving | LoginPhase::LoggingOut
        ) {
            return;
        }
        if index == 0 {
            self.begin_bili_qr();
        } else if index == 1 && self.bili_account_name().is_some() {
            self.begin_bili_logout();
        }
    }
    pub(super) fn tick_bili_login(&mut self) {
        if let Some(generation) = self.api.bili.auth.take_expired() {
            self.bili_login.status = self
                .lang_text(
                    "B站登录已过期，已恢复游客模式，请重新扫码",
                    "Bilibili login expired; using guest mode. Scan again to sign in.",
                )
                .into();
            self.set_runtime_status(self.bili_login.status.clone());
            let store = self.api.bili.auth.clone();
            self.bili_login.maintenance = Some(spawn_shared(
                Box::pin(async move {
                    Some(
                        compio::runtime::spawn_blocking(move || {
                            store.clear_expired(bili_session::path(), generation)
                        })
                        .await
                        .map_err(|_| "Bilibili session cleanup failed".to_string())
                        .and_then(|r| r.map_err(|e| e.to_string())),
                    )
                }),
                self.wake.clone(),
            ));
        }
        if let Some(result) = peek_shared_future(&self.bili_login.maintenance).cloned() {
            self.bili_login.maintenance = None;
            if let Err(error) = result {
                self.set_runtime_status(error);
            }
        }
        if let Some((generation, result)) = peek_shared_future(&self.bili_login.health).cloned() {
            self.bili_login.health = None;
            match result {
                Ok(AccountStatus::Expired) => {
                    self.api.bili.auth.expire(generation);
                }
                Ok(AccountStatus::Valid(session)) => {
                    if self.api.bili.auth.snapshot().0 == generation {
                        self.api
                            .bili
                            .auth
                            .update_profile(generation, session.nickname.clone());
                        self.bili_login.status = format!(
                            "{}：{}",
                            self.lang_text("已登录B站", "Signed in to Bilibili"),
                            session.nickname
                        );
                    }
                }
                Err(error) if self.api.bili.auth.snapshot().0 == generation => {
                    self.bili_login.status = format!(
                        "{}: {error}",
                        self.lang_text(
                            "账号校验暂不可用，已保留登录凭据",
                            "Account check unavailable; credentials retained"
                        )
                    );
                }
                Err(_) => {}
            }
        }
        if let Some(result) = peek_shared_future(&self.bili_login.task).cloned() {
            self.bili_login.task = None;
            match result {
                Err(error) => {
                    self.bili_login.phase = LoginPhase::Idle;
                    self.bili_login.status = error;
                    self.bili_login.qr = None;
                    self.bili_login.qr_text = None;
                }
                Ok(LoginResult::Created(qr)) => {
                    use qrcode::{QrCode, render::unicode};
                    self.bili_login.qr_text = QrCode::new(qr.url.as_bytes())
                        .ok()
                        .map(|q| q.render::<unicode::Dense1x2>().quiet_zone(true).build());
                    if self.bili_login.qr_text.is_some() {
                        self.bili_login.phase = LoginPhase::Waiting;
                        self.bili_login.status = self
                            .lang_text("请使用哔哩哔哩 App 扫码", "Scan with the Bilibili app")
                            .into();
                        self.bili_login.qr = Some(qr);
                        self.bili_login.next_poll =
                            Some(Instant::now() + Duration::from_millis(1500));
                    } else {
                        self.bili_login.phase = LoginPhase::Idle;
                        self.bili_login.status = self
                            .lang_text(
                                "二维码生成失败，请刷新",
                                "QR rendering failed; refresh to retry",
                            )
                            .into();
                    }
                }
                Ok(LoginResult::Polled(qr, status)) => match status {
                    QrStatus::Waiting | QrStatus::Scanned => {
                        let scanned = matches!(status, QrStatus::Scanned);
                        self.bili_login.phase = if scanned {
                            LoginPhase::Scanned
                        } else {
                            LoginPhase::Waiting
                        };
                        self.bili_login.status = if scanned {
                            self.lang_text(
                                "已扫码，请在手机上确认登录",
                                "Scanned; confirm login on your phone",
                            )
                        } else {
                            self.lang_text("等待扫码", "Waiting for scan")
                        }
                        .into();
                        self.bili_login.qr = Some(qr);
                        self.bili_login.next_poll =
                            Some(Instant::now() + Duration::from_millis(1500));
                    }
                    QrStatus::Expired => {
                        self.bili_login.phase = LoginPhase::Expired;
                        self.bili_login.qr_text = None;
                        self.bili_login.status = self
                            .lang_text("二维码已过期，按 R 刷新", "QR expired; press R to refresh")
                            .into();
                    }
                    QrStatus::Confirmed(session) => {
                        self.bili_login.phase = LoginPhase::Saving;
                        self.bili_login.qr_text = None;
                        self.bili_login.status = self
                            .lang_text("正在验证账号并保存…", "Verifying and saving account…")
                            .into();
                        let client = self.api.bili.clone();
                        self.bili_login.task = Some(spawn_shared(
                            Box::pin(async move {
                                Some(
                                    client
                                        .check_account(session)
                                        .await
                                        .map(LoginResult::Confirmed)
                                        .map_err(|e| e.to_string()),
                                )
                            }),
                            self.wake.clone(),
                        ));
                    }
                },
                Ok(LoginResult::Confirmed(AccountStatus::Expired)) => {
                    self.bili_login.phase = LoginPhase::Expired;
                    self.bili_login.status = self
                        .lang_text(
                            "新登录会话无效，请重新扫码",
                            "New session is invalid; scan again",
                        )
                        .into();
                }
                Ok(LoginResult::Confirmed(AccountStatus::Valid(session))) => {
                    let store = self.api.bili.auth.clone();
                    let operation = self.bili_login.operation;
                    self.bili_login.task = Some(spawn_shared(
                        Box::pin(async move {
                            Some(
                                compio::runtime::spawn_blocking(move || {
                                    store.commit(bili_session::path(), session, operation)
                                })
                                .await
                                .map_err(|_| "Bilibili session save failed".to_string())
                                .and_then(|r| {
                                    r.map(LoginResult::Committed).map_err(|e| e.to_string())
                                }),
                            )
                        }),
                        self.wake.clone(),
                    ));
                }
                Ok(LoginResult::Committed(true)) => {
                    self.cancel_bili_qr();
                    self.bili_login.status = format!(
                        "{}：{}",
                        self.lang_text("已登录B站", "Signed in to Bilibili"),
                        self.bili_account_name().unwrap_or_default()
                    );
                    self.set_runtime_status(self.bili_login.status.clone());
                    if self.page == Page::Login {
                        self.close_overlay();
                        self.page = Page::Home;
                        self.ensure_local_sidebar();
                        self.bili_login.restore_memory = true;
                    }
                }
                Ok(LoginResult::LoggedOut(true)) => {
                    self.bili_login.phase = LoginPhase::Idle;
                    self.bili_login.status = self
                        .lang_text(
                            "已退出B站账号，使用游客模式",
                            "Signed out of Bilibili; using guest mode",
                        )
                        .into();
                    self.set_runtime_status(self.bili_login.status.clone());
                }
                Ok(LoginResult::Committed(false) | LoginResult::LoggedOut(false)) => {
                    self.bili_login.phase = LoginPhase::Idle;
                }
            }
        }
        if self.overlay == Some(Overlay::BiliAccount)
            && self.bili_login.task.is_none()
            && matches!(
                self.bili_login.phase,
                LoginPhase::Waiting | LoginPhase::Scanned
            )
            && self
                .bili_login
                .next_poll
                .is_some_and(|time| Instant::now() >= time)
            && let Some(mut qr) = self.bili_login.qr.take()
        {
            let client = self.api.bili.clone();
            self.bili_login.task = Some(spawn_shared(
                Box::pin(async move {
                    Some(
                        client
                            .poll_qr(&mut qr)
                            .await
                            .map(|status| LoginResult::Polled(qr, status))
                            .map_err(|e| e.to_string()),
                    )
                }),
                self.wake.clone(),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{assets, bili_session::BiliSession};
    use crossterm::event::KeyModifiers;
    use std::collections::BTreeMap;

    async fn settle(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.bili_login.task.is_some() && Instant::now() < deadline {
            compio::time::sleep(Duration::from_millis(1)).await;
            app.tick_bili_login();
        }
        assert!(app.bili_login.task.is_none());
    }
    #[compio::test]
    #[ignore = "Requires isolated CNMPLAYER_ASSET_DIR and Linux audio; uses synthetic account data"]
    async fn linux_bili_account_ui_and_session() {
        let root = assets::resolve_asset_root();
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("cnmplayer-bili-validation-")
        );
        assets::ensure_assets_ready().unwrap();
        let mut config = crate::data::config::Config::default();
        config.cache.path = Some(root.join("cache").display().to_string());
        config.cache.clean_on_startup = false;
        let theme = crate::data::theme_loader::ThemeLoader::load(&config.theme).unwrap();
        let mut app = App::new(config, theme).await.unwrap();
        app.page = Page::Login;
        app.handle_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE))
            .await;
        assert_eq!(app.overlay, Some(Overlay::BiliAccount));
        let cancelled = app.bili_login.operation;
        // Substitute the completed transport result, then exercise the real controller/render path.
        app.bili_login.task = Some(spawn_shared(
            Box::pin(async {
                Some(Ok(LoginResult::Created(QrSession {
                    key: "synthetic-key".into(),
                    url: "https://account.bilibili.com/h5/account-h5/auth/scan-web?key=synthetic"
                        .into(),
                    cookies: BTreeMap::new(),
                })))
            }),
            app.wake.clone(),
        ));
        settle(&mut app).await;
        assert!(app.bili_login.qr_text.is_some());
        app.bili_login.next_poll = None;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 45)).unwrap();
        terminal
            .draw(|f| crate::ui::draw_settings(f, &mut app))
            .unwrap();
        assert_eq!(app.settings.item_hits.len(), 2);
        assert!(
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .any(|c| c.bg == ratatui::style::Color::White)
        );
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await;
        assert!(app.bili_login.qr_text.is_none());
        assert!(app.overlay.is_none());
        let session = BiliSession {
            cookies: BTreeMap::from([
                ("SESSDATA".into(), "synthetic-secret".into()),
                ("bili_jct".into(), "csrf".into()),
                ("DedeUserID".into(), "17".into()),
            ]),
            uid: 17,
            nickname: "Synthetic user".into(),
        };
        assert!(
            !app.api
                .bili
                .auth
                .commit(bili_session::path(), session.clone(), cancelled)
                .unwrap()
        );
        assert!(!bili_session::path().exists());
        app.handle_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE))
            .await;
        let copy = session.clone();
        app.bili_login.task = Some(spawn_shared(
            Box::pin(async move { Some(Ok(LoginResult::Confirmed(AccountStatus::Valid(copy)))) }),
            app.wake.clone(),
        ));
        settle(&mut app).await;
        assert_eq!(app.page, Page::Home);
        assert_eq!(app.bili_account_name().as_deref(), Some("Synthetic user"));
        assert_eq!(bili_session::load().unwrap().unwrap().uid, 17);
        app.api.set_test_cookie("MUSIC_U=synthetic-netease");
        // Existing queue/favorites remain when signing out of Bilibili.
        let part = super::super::bili::BiliTrack {
            id: "bili:BV1fE411i74u:123".into(),
            title: "part".into(),
            artist: "UP".into(),
            album: "album".into(),
            duration_ms: 1000,
            cover_url: None,
        };
        app.local_favorites.tracks.push(part.clone());
        app.playback.playback_queue.push(
            super::super::playback_controller::PlaybackTrack::from_playlist_track(&part.playlist())
                .unwrap(),
        );
        app.overlay = Some(Overlay::Settings);
        app.settings.selected = 8;
        app.handle_settings_root_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await;
        assert_eq!(app.overlay, Some(Overlay::BiliAccount));
        app.bili_login.health = None;
        app.handle_bili_account_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_bili_account_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        settle(&mut app).await;
        assert!(app.bili_account_name().is_none());
        assert!(bili_session::load().unwrap().is_none());
        assert_eq!(
            app.api.session_cookie().as_deref(),
            Some("MUSIC_U=synthetic-netease")
        );
        assert_eq!(app.playback.playback_queue.len(), 1);
        assert_eq!(app.local_favorites.tracks.len(), 1);
        app.close_overlay();
        eprintln!(
            "F5, QR render, cancellation, session save, settings entry, isolated logout and data preservation passed"
        );
    }
}
