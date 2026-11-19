use super::bili::{BiliTrack, is_bili};
use super::cover_state::CoverFetchState;
use super::search_controller::{SearchItem, SearchItemKind};
use super::{App, Page};
use crate::data::{assets, atomic_file};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(super) const LOCAL_FAVORITES: &str = "bili-local-favorites";
#[derive(Default, Serialize, Deserialize)]
pub(super) struct LocalFavorites {
    pub(super) tracks: Vec<BiliTrack>,
    #[serde(skip)]
    pub(super) error: Option<String>,
}
impl LocalFavorites {
    pub(super) fn load() -> Self {
        let path = assets::resolve_asset_path(Path::new("bili/favorites.json"));
        match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Self>(&bytes) {
                Ok(value)
                    if value
                        .tracks
                        .iter()
                        .all(|t| super::bili::parse_id(&t.id).is_ok()) =>
                {
                    value
                }
                _ => Self {
                    error: Some("本地收藏文件损坏，未覆盖原文件".into()),
                    ..Default::default()
                },
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(_) => Self {
                error: Some("无法读取本地收藏文件".into()),
                ..Default::default()
            },
        }
    }
    pub(super) fn contains(&self, id: &str) -> bool {
        self.tracks.iter().any(|t| t.id == id)
    }
}
pub(super) fn search_item(track: BiliTrack) -> SearchItem {
    let video = track.id.starts_with("bili-video:");
    SearchItem {
        kind: if video {
            SearchItemKind::Playlist
        } else {
            SearchItemKind::Song
        },
        left_label: format!("[bili] {} - {}", track.title, track.artist),
        right_label: super::tracks::format_duration(track.duration_ms),
        song_id: (!video).then(|| track.id.clone()),
        playlist_id: video.then_some(track.id),
        album_id: None,
        artist_id: None,
        title: Some(track.title),
        artist: Some(track.artist),
        album: Some(track.album),
        duration_ms: Some(track.duration_ms),
        cover_url: track.cover_url,
        cover: CoverFetchState::default(),
    }
}
impl App {
    pub(crate) fn is_netease_logged_in(&self) -> bool {
        self.api.session_cookie().is_some()
    }
    pub(super) async fn open_bili_video(&mut self, input: &str) -> Result<()> {
        let input = self.api.bili.resolve_input(input).await?;
        if let Some(link) = super::bili::collection_link(&input) {
            self.open_bili_collection_link(link);
            return Ok(());
        }
        let details = self.api.bili.video_details(&input).await?;
        let (tracks, start, collection) = (details.tracks, details.start, details.collection);
        self.cancel_collection_load();
        if tracks.len() == 1 {
            let playback = super::playback_controller::PlaybackTrack::from_playlist_track(
                &tracks[0].playlist(),
            )
            .unwrap();
            self.playback.replace_queue(
                vec![playback],
                None,
                tracks[0].cover_url.clone(),
                None,
                None,
            );
            self.play_queue_index(0, true).await;
            if collection.is_some() {
                self.show_bili_tracks(tracks[0].album.clone(), tracks, Page::Search);
            }
        } else {
            self.show_bili_tracks(tracks[0].album.clone(), tracks, Page::Search);
            self.browse.playlist.focused_idx = start;
        }
        if collection.is_some() {
            self.browse.playlist.bili_collection = collection;
        }
        Ok(())
    }
    pub(super) fn show_bili_tracks(
        &mut self,
        title: String,
        tracks: Vec<BiliTrack>,
        return_page: Page,
    ) {
        self.browse.playlist_fetch = None;
        self.browse.playlist = super::playlist::PlaylistState::default();
        self.browse.playlist.id = tracks
            .first()
            .and_then(|t| super::bili::parse_id(&t.id).ok())
            .map(|(bv, _)| format!("bili-parts:{bv}"));
        self.browse.playlist.title = title;
        self.browse.playlist.artist = "Bilibili".into();
        self.browse.playlist.description = self
            .lang_text(
                "Enter 播放 · Ctrl+J 加入队列",
                "Enter play · Ctrl+J add to queue",
            )
            .into();
        self.browse.playlist.total_tracks = Some(tracks.len());
        if let Some(url) = tracks.first().and_then(|t| t.cover_url.clone()) {
            self.browse.playlist.cover.load(self.api.clone(), url);
        }
        self.browse
            .playlist
            .set_tracks(tracks.iter().map(BiliTrack::playlist).collect());
        self.playlist_return_page = return_page;
        self.page = Page::Playlist;
    }
    pub(super) fn open_local_favorites(&mut self) {
        if let Some(error) = self.local_favorites.error.clone() {
            self.set_runtime_status(error);
        }
        self.show_bili_tracks(
            self.lang_text("本地收藏", "Local favorites").into(),
            self.local_favorites.tracks.clone(),
            Page::Home,
        );
        self.browse.playlist.id = Some(LOCAL_FAVORITES.into());
    }
    pub(super) fn toggle_local_favorite(&mut self) -> Result<()> {
        ensure!(
            self.local_favorites.error.is_none(),
            "本地收藏文件不可用，已保留原文件"
        );
        let Some(track) = self.playback.now_playing.as_ref() else {
            return Ok(());
        };
        if !is_bili(&track.song_id) {
            return Ok(());
        }
        let mut tracks = self.local_favorites.tracks.clone();
        if self.local_favorites.contains(&track.song_id) {
            tracks.retain(|t| t.id != track.song_id);
        } else {
            tracks.push(BiliTrack {
                id: track.song_id.clone(),
                title: track.title.clone(),
                artist: track.artist.clone(),
                album: track.album.clone(),
                duration_ms: track.duration_ms,
                cover_url: track.cover_url.clone(),
            });
        }
        let bytes = serde_json::to_vec_pretty(&LocalFavorites {
            tracks: tracks.clone(),
            error: None,
        })?;
        let path = assets::resolve_asset_path(Path::new("bili/favorites.json"));
        self.persistence
            .enqueue(move || atomic_file::write_atomic(&path, &bytes))
            .context("保存本地收藏失败")?;
        self.local_favorites.tracks = tracks;
        self.playback.now_playing_liked = self.local_favorites.contains(&track.song_id);
        if let Some(entry) = self
            .browse
            .home_sidebar
            .created_playlists
            .iter_mut()
            .find(|p| p.id.as_deref() == Some(LOCAL_FAVORITES))
        {
            entry.track_count = self.local_favorites.tracks.len();
        }
        if self.browse.playlist.id.as_deref() == Some(LOCAL_FAVORITES) {
            let focused = self.browse.playlist.focused_idx;
            self.browse.playlist.set_tracks(
                self.local_favorites
                    .tracks
                    .iter()
                    .map(BiliTrack::playlist)
                    .collect(),
            );
            self.browse.playlist.total_tracks = Some(self.local_favorites.tracks.len());
            self.browse.playlist.focused_idx =
                focused.min(self.local_favorites.tracks.len().saturating_sub(1));
        }
        self.set_runtime_status(self.lang_text("本地收藏已更新", "Local favorites updated"));
        Ok(())
    }
    pub(super) fn ensure_local_sidebar(&mut self) {
        if !self
            .browse
            .home_sidebar
            .created_playlists
            .iter()
            .any(|p| p.id.as_deref() == Some(LOCAL_FAVORITES))
        {
            self.browse.home_sidebar.created_playlists.insert(
                0,
                super::sidebar::HomeSidebarPlaylist {
                    kind: super::sidebar::HomeSidebarItemKind::Playlist,
                    id: Some(LOCAL_FAVORITES.into()),
                    title: self.lang_text("本地收藏", "Local favorites").into(),
                    creator: "Bilibili".into(),
                    track_count: self.local_favorites.tracks.len(),
                },
            );
        }
        self.append_collection_sidebar();
    }
    pub(super) async fn enqueue_focused_bili_video(&mut self) -> bool {
        let Some(bv) = self
            .search
            .results()
            .get(self.search.focused_idx)
            .and_then(|i| i.playlist_id.as_deref())
            .and_then(|id| id.strip_prefix("bili-video:"))
            .map(str::to_string)
        else {
            return false;
        };
        match self.api.bili.video(&bv).await {
            Ok(tracks) if tracks.len() == 1 => {
                if let Some(track) = super::playback_controller::PlaybackTrack::from_playlist_track(
                    &tracks[0].playlist(),
                ) {
                    self.append_queue_track(track);
                }
            }
            Ok(tracks) => self.show_bili_tracks(tracks[0].album.clone(), tracks, Page::Search),
            Err(err) => self.set_runtime_status(format!("Bilibili: {err}")),
        }
        true
    }
    fn append_queue_track(&mut self, track: super::playback_controller::PlaybackTrack) {
        self.playback.playback_queue.push(track);
        self.playback.pagination = None;
        self.playback.playback_queue_source_id = None;
        self.playback.playback_queue_cover_url = None;
        self.playback.playback_queue_cover = None;
        self.persist_playback_memory();
        self.set_runtime_status(self.lang_text("已加入播放队列", "Added to queue"));
    }
    pub(super) fn enqueue_focused_track(&mut self) {
        let track = match self.page {
            Page::Search => self
                .search
                .results()
                .get(self.search.focused_idx)
                .and_then(super::playback_controller::PlaybackTrack::from_search_item),
            Page::Playlist => self
                .browse
                .playlist
                .tracks
                .get(self.browse.playlist.focused_idx)
                .and_then(super::playback_controller::PlaybackTrack::from_playlist_track),
            _ => None,
        };
        if let Some(track) = track {
            self.append_queue_track(track);
        } else {
            self.set_runtime_status(
                self.lang_text("请先展开视频分 P 列表", "Open the video's parts first"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn video_search_items_cannot_be_mistaken_for_playable_netease_songs() {
        let video = BiliTrack {
            id: "bili-video:BV1fE411i74u".into(),
            title: "video".into(),
            artist: "UP".into(),
            album: "album".into(),
            duration_ms: 1000,
            cover_url: None,
        };
        let item = search_item(video);
        assert!(item.song_id.is_none());
        assert!(
            super::super::playback_controller::PlaybackTrack::from_search_item(&item).is_none()
        );
    }
    #[test]
    fn favorites_require_a_track_list_and_keep_part_identity() {
        assert!(serde_json::from_str::<LocalFavorites>("{}").is_err());
        let favorite = LocalFavorites {
            tracks: vec![BiliTrack {
                id: "bili:BV1fE411i74u:123".into(),
                title: "P1".into(),
                artist: "UP".into(),
                album: "album".into(),
                duration_ms: 1000,
                cover_url: None,
            }],
            error: None,
        };
        let restored: LocalFavorites =
            serde_json::from_slice(&serde_json::to_vec(&favorite).unwrap()).unwrap();
        assert!(restored.contains("bili:BV1fE411i74u:123"));
        assert!(!restored.contains("bili:BV1fE411i74u:456"));
    }
    #[compio::test]
    #[ignore = "Requires isolated CNMPLAYER_ASSET_DIR, Bilibili and Linux audio"]
    async fn live_bili_app_flow() {
        let root = assets::resolve_asset_root();
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("cnmplayer-bili-validation-"),
            "Use an isolated validation directory"
        );
        assets::ensure_assets_ready().unwrap();
        let mut config = crate::data::config::Config::default();
        config.cache.path = Some(root.join("cache").display().to_string());
        config.cache.clean_on_startup = false;
        config.playback_memory = true;
        let theme = crate::data::theme_loader::ThemeLoader::load(&config.theme).unwrap();
        let mut app = App::new(config, theme).await.unwrap();
        app.page = Page::Login;
        app.handle_login_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE))
            .await;
        assert_eq!(app.page, Page::Home);
        assert!(!app.is_netease_logged_in());
        app.input
            .set_text("https://www.bilibili.com/video/BV1fE411i74u/?p=2".into());
        app.handle_search_box_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await;
        assert_eq!(app.page, Page::Playlist);
        assert_eq!(app.browse.playlist.tracks.len(), 28);
        assert_eq!(app.browse.playlist.focused_idx, 1);
        app.handle_playlist_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL))
            .await;
        assert_eq!(app.playback.playback_queue.len(), 1);
        assert!(is_bili(&app.playback.playback_queue[0].song_id));
        app.playback.now_playing = Some(app.playback.playback_queue[0].clone());
        app.toggle_like_hotkey();
        app.flush_persistence().unwrap();
        assert_eq!(LocalFavorites::load().tracks.len(), 1);
        assert!(app.playback.now_playing_liked);
        let mut netease = app.browse.playlist.tracks[0].clone();
        netease.id = Some("123456".into());
        app.browse.playlist.set_tracks(vec![netease]);
        app.browse.playlist.focused_idx = 0;
        app.enqueue_focused_track();
        app.flush_persistence().unwrap();
        let restored = crate::data::playback_session::load().unwrap().unwrap();
        assert_eq!(restored.queue.len(), 2);
        assert!(is_bili(&restored.queue[0].song_id));
        assert_eq!(restored.queue[1].song_id, "123456");
        app.open_local_favorites();
        assert_eq!(app.browse.playlist.tracks.len(), 1);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        app.toggle_like_hotkey();
        app.flush_persistence().unwrap();
        assert!(LocalFavorites::load().tracks.is_empty());
        assert!(app.browse.playlist.tracks.is_empty());
        eprintln!(
            "Guest entry, 28 parts, p=2 focus, mixed queue, playback memory, favorites and TUI render passed"
        );
    }
}
