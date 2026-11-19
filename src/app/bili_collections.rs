use super::bili::{CollectionLink, CollectionLoad, CollectionRef};
use super::input_controller::HitRect;
use super::owned_task::{SharedTask, peek_shared, spawn_shared};
use super::{App, Page};
use crate::data::{assets, atomic_file};
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::Path};
type CollectionTask =
    std::pin::Pin<Box<dyn Future<Output = Option<Result<CollectionLoad, String>>>>>;

#[derive(Serialize, Deserialize)]
pub(super) struct CollectionFavorites {
    version: u8,
    pub(super) collections: Vec<CollectionRef>,
    #[serde(skip)]
    error: Option<String>,
}
impl Default for CollectionFavorites {
    fn default() -> Self {
        Self {
            version: 1,
            collections: Vec::new(),
            error: None,
        }
    }
}
impl CollectionFavorites {
    pub(super) fn load() -> Self {
        let path = assets::resolve_asset_path(Path::new("bili/collections.json"));
        match std::fs::read(path) {
            Ok(raw) => Self::parse(&raw).unwrap_or_else(|_| Self {
                error: Some("本地合集收藏文件损坏，已保留原文件".into()),
                ..Default::default()
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(_) => Self {
                error: Some("无法读取本地合集收藏文件，已保留原文件".into()),
                ..Default::default()
            },
        }
    }
    fn parse(raw: &[u8]) -> Result<Self> {
        let value: Self = serde_json::from_slice(raw)?;
        ensure!(
            value.version == 1,
            "Unsupported collection favorites version"
        );
        let mut seen = HashSet::new();
        for collection in &value.collections {
            collection.validate()?;
            ensure!(seen.insert(collection.id), "Duplicate collection favorite");
        }
        Ok(value)
    }
    fn contains(&self, id: u64) -> bool {
        self.collections.iter().any(|c| c.id == id)
    }
}
#[derive(Clone, Copy)]
pub(crate) enum CollectionAction {
    Open,
    Enqueue,
    Favorite,
    Refresh,
}
struct PendingCollection {
    generation: u64,
    future: SharedTask<Result<CollectionLoad, String>>,
}
#[derive(Default)]
pub(crate) struct CollectionController {
    pub(super) favorites: CollectionFavorites,
    pending: Option<PendingCollection>,
    pub(super) hits: Vec<(HitRect, CollectionAction)>,
}
impl CollectionController {
    pub(super) fn new(favorites: CollectionFavorites) -> Self {
        Self {
            favorites,
            ..Default::default()
        }
    }
}
impl App {
    pub(crate) fn collection_is_favorite(&self) -> bool {
        self.browse
            .playlist
            .bili_collection
            .as_ref()
            .is_some_and(|c| self.bili_collections.favorites.contains(c.id))
    }
    pub(crate) fn collection_loading(&self) -> bool {
        self.bili_collections
            .pending
            .as_ref()
            .is_some_and(|p| p.generation == self.browse.playlist.generation)
    }
    pub(crate) fn push_collection_hit(&mut self, rect: HitRect, action: CollectionAction) {
        self.bili_collections.hits.push((rect, action));
    }
    pub(super) fn open_bili_collection(&mut self, reference: CollectionRef) {
        let client = self.api.bili.clone();
        let job_ref = reference.clone();
        self.begin_collection_page(
            reference,
            Box::pin(async move {
                Some(
                    client
                        .collection_from_member(job_ref)
                        .await
                        .map_err(|e| e.to_string()),
                )
            }),
        );
    }
    pub(super) fn open_bili_collection_link(&mut self, link: CollectionLink) {
        let client = self.api.bili.clone();
        // The URL provides mid/season ID; the first page supplies the canonical title and anchor.
        let reference = CollectionRef {
            id: link.id,
            mid: link.mid,
            anchor_bvid: String::new(),
            title: self.lang_text("B站合集", "Bilibili collection").into(),
            video_count: 0,
            cover_url: None,
        };
        self.begin_collection_page(
            reference,
            Box::pin(async move {
                Some(
                    client
                        .collection_from_link(link)
                        .await
                        .map_err(|e| e.to_string()),
                )
            }),
        );
    }
    fn begin_collection_page(&mut self, reference: CollectionRef, task: CollectionTask) {
        let return_page = if self.page == Page::Home {
            Page::Home
        } else {
            Page::Search
        };
        self.browse.playlist_fetch = None;
        self.playlist_section_return_snapshot = None;
        self.browse.playlist = super::playlist::PlaylistState::default();
        self.browse.playlist.id = Some(reference.source_id());
        self.browse.playlist.title = reference.title.clone();
        self.browse.playlist.artist = "Bilibili".into();
        self.browse.playlist.description = self
            .lang_text(
                "正在读取合集及视频分 P… Esc 取消",
                "Loading collection and video parts… Esc cancels",
            )
            .into();
        self.browse.playlist.is_bili_collection = true;
        self.browse.playlist.bili_collection = Some(reference);
        self.playlist_return_page = return_page;
        self.page = Page::Playlist;
        self.bili_collections.pending = Some(PendingCollection {
            generation: self.browse.playlist.generation,
            future: spawn_shared(task, self.wake.clone()),
        });
    }
    pub(super) fn tick_bili_collections(&mut self) {
        let Some(pending) = self.bili_collections.pending.as_ref() else {
            return;
        };
        if self.page != Page::Playlist
            || pending.generation != self.browse.playlist.generation
            || !self.browse.playlist.is_bili_collection
        {
            self.bili_collections.pending = None;
            return;
        }
        let Some(result) = peek_shared(&pending.future).cloned() else {
            return;
        };
        self.bili_collections.pending = None;
        match result {
            Ok(load) => {
                self.browse.playlist.title = load.collection.title.clone();
                self.browse.playlist.id = Some(load.collection.source_id());
                self.browse.playlist.total_tracks = Some(load.tracks.len());
                self.browse.playlist.description = format!(
                    "{} {} · {} {} · {} {}",
                    load.videos,
                    self.lang_text("个视频", "videos"),
                    load.tracks.len(),
                    self.lang_text("个音轨", "audio parts"),
                    load.skipped.len(),
                    self.lang_text("个失效视频已跳过", "unavailable videos skipped")
                );
                self.browse.playlist.set_tracks(
                    load.tracks
                        .iter()
                        .map(super::bili::BiliTrack::playlist)
                        .collect(),
                );
                if let Some(url) = load.collection.cover_url.clone() {
                    self.browse.playlist.cover.load(self.api.clone(), url);
                }
                if !load.skipped.is_empty() {
                    self.set_runtime_status(format!(
                        "{}: {}",
                        self.lang_text("已跳过失效/无权限视频", "Skipped unavailable videos"),
                        load.skipped.join(", ")
                    ));
                }
                if self.bili_collections.favorites.contains(load.collection.id)
                    && let Err(error) = self.save_collection_favorite(load.collection.clone(), true)
                {
                    self.set_runtime_status(error.to_string());
                }
                self.browse.playlist.bili_collection = Some(load.collection);
            }
            Err(error) => {
                self.browse.playlist.description = format!(
                    "{}: {error}",
                    self.lang_text(
                        "合集加载失败，Ctrl+R 重试",
                        "Collection load failed; Ctrl+R retries"
                    )
                );
                self.set_runtime_status(self.browse.playlist.description.clone());
            }
        }
    }
    pub(super) fn cancel_collection_load(&mut self) {
        self.bili_collections.pending = None;
    }
    pub(crate) fn handle_collection_action(&mut self, action: CollectionAction) {
        let Some(collection) = self.browse.playlist.bili_collection.clone() else {
            return;
        };
        match action {
            CollectionAction::Open | CollectionAction::Refresh => {
                if collection.anchor_bvid.is_empty() {
                    self.open_bili_collection_link(CollectionLink {
                        mid: collection.mid,
                        id: collection.id,
                    });
                } else {
                    self.open_bili_collection(collection);
                }
            }
            CollectionAction::Enqueue
                if self.browse.playlist.is_bili_collection && !self.collection_loading() =>
            {
                let tracks = self
                    .browse
                    .playlist
                    .tracks
                    .iter()
                    .filter_map(super::playback_controller::PlaybackTrack::from_playlist_track)
                    .collect::<Vec<_>>();
                if tracks.is_empty() {
                    self.set_runtime_status(
                        self.lang_text("合集尚无可加入的音轨", "No collection tracks to enqueue"),
                    );
                    return;
                }
                let count = tracks.len();
                self.playback.playback_queue.extend(tracks);
                self.playback.pagination = None;
                self.playback.playback_queue_source_id = None;
                self.playback.playback_queue_cover_url = None;
                self.playback.playback_queue_cover = None;
                self.persist_playback_memory();
                self.set_runtime_status(format!(
                    "{} {count}",
                    self.lang_text("合集音轨已加入队列：", "Collection tracks queued:")
                ));
            }
            CollectionAction::Favorite if !self.collection_loading() => {
                let add = !self.bili_collections.favorites.contains(collection.id);
                match self.save_collection_favorite(collection, add) {
                    Ok(()) => self.set_runtime_status(if add {
                        self.lang_text("已收藏整个合集", "Collection saved locally")
                    } else {
                        self.lang_text("已取消合集收藏", "Collection removed from local favorites")
                    }),
                    Err(error) => self.set_runtime_status(error.to_string()),
                }
            }
            _ => {}
        }
    }
    fn save_collection_favorite(&mut self, collection: CollectionRef, add: bool) -> Result<()> {
        ensure!(
            self.bili_collections.favorites.error.is_none(),
            "本地合集收藏不可写，已保留原文件"
        );
        if add {
            collection.validate()?;
        } else {
            ensure!(collection.id > 0, "Invalid collection ID");
        }
        let mut values = self.bili_collections.favorites.collections.clone();
        if add {
            if let Some(existing) = values.iter_mut().find(|c| c.id == collection.id) {
                *existing = collection;
            } else {
                values.push(collection);
            }
        } else {
            values.retain(|c| c.id != collection.id);
        }
        let raw = serde_json::to_vec_pretty(&CollectionFavorites {
            version: 1,
            collections: values.clone(),
            error: None,
        })?;
        let path = assets::resolve_asset_path(Path::new("bili/collections.json"));
        self.persistence
            .enqueue(move || atomic_file::write_atomic(&path, &raw))
            .map_err(|_| anyhow!("Cannot queue collection favorite save"))?;
        self.bili_collections.favorites.collections = values;
        self.ensure_local_sidebar();
        Ok(())
    }
    pub(super) fn append_collection_sidebar(&mut self) {
        self.browse.home_sidebar.created_playlists.retain(|p| {
            !p.id
                .as_deref()
                .is_some_and(|id| id.starts_with("bili-collection:"))
        });
        for collection in &self.bili_collections.favorites.collections {
            self.browse
                .home_sidebar
                .created_playlists
                .push(super::sidebar::HomeSidebarPlaylist {
                    kind: super::sidebar::HomeSidebarItemKind::Playlist,
                    id: Some(collection.source_id()),
                    title: format!(
                        "{} · {}",
                        self.lang_text("合集", "Collection"),
                        collection.title
                    ),
                    creator: "Bilibili".into(),
                    track_count: collection.video_count,
                });
        }
        self.browse.home_sidebar.clamp_focus();
    }
    pub(super) fn open_sidebar_collection(&mut self, id: &str) -> bool {
        if !id.starts_with("bili-collection:") {
            return false;
        }
        if let Some(collection) = self
            .bili_collections
            .favorites
            .collections
            .iter()
            .find(|c| c.source_id() == id)
            .cloned()
        {
            self.open_bili_collection(collection);
        }
        true
    }
}

#[cfg(test)]
mod tests;
