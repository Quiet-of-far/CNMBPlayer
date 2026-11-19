use super::super::bili::BiliTrack;
use super::*;
fn reference() -> CollectionRef {
    CollectionRef {
        id: 42,
        mid: 7,
        anchor_bvid: "BV1ReJD6DEJP".into(),
        title: "Collection".into(),
        video_count: 2,
        cover_url: None,
    }
}
fn load() -> CollectionLoad {
    CollectionLoad {
        collection: reference(),
        videos: 2,
        skipped: Vec::new(),
        tracks: vec![
            BiliTrack {
                id: "bili:BV1ReJD6DEJP:1".into(),
                title: "Video one · P1".into(),
                artist: "UP".into(),
                album: "one".into(),
                duration_ms: 1000,
                cover_url: None,
            },
            BiliTrack {
                id: "bili:BV1ReJD6DEJP:2".into(),
                title: "Video one · P2".into(),
                artist: "UP".into(),
                album: "one".into(),
                duration_ms: 1000,
                cover_url: None,
            },
            BiliTrack {
                id: "bili:BV1UWhJ6jEG9:3".into(),
                title: "Video two".into(),
                artist: "UP".into(),
                album: "two".into(),
                duration_ms: 1000,
                cover_url: None,
            },
        ],
    }
}
#[test]
fn favorites_roundtrip_preserves_collection_identity_and_rejects_bad_files() {
    let value = CollectionFavorites {
        version: 1,
        collections: vec![reference()],
        error: None,
    };
    let raw = serde_json::to_vec(&value).unwrap();
    let restored = CollectionFavorites::parse(&raw).unwrap();
    assert_eq!(restored.collections.len(), 1);
    assert!(restored.contains(42));
    assert_eq!(restored.collections[0].source_id(), "bili-collection:42");
    for raw in [
        br#"{}"#.as_slice(),
        br#"{"version":2,"collections":[]}"#.as_slice(),
        br#"{"version":1,"collections":[{"id":0}]}"#.as_slice(),
    ] {
        assert!(CollectionFavorites::parse(raw).is_err());
    }
    let duplicate = CollectionFavorites {
        version: 1,
        collections: vec![reference(), reference()],
        error: None,
    };
    assert!(CollectionFavorites::parse(&serde_json::to_vec(&duplicate).unwrap()).is_err());
}
async fn settle(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.bili_collections.pending.is_some() && std::time::Instant::now() < deadline {
        compio::time::sleep(std::time::Duration::from_millis(1)).await;
        app.tick_bili_collections();
    }
    assert!(app.bili_collections.pending.is_none());
}
fn complete(app: &mut App, value: CollectionLoad) {
    let generation = app.browse.playlist.generation;
    app.bili_collections.pending = Some(PendingCollection {
        generation,
        future: spawn_shared(Box::pin(async move { Some(Ok(value)) }), app.wake.clone()),
    });
}
#[compio::test]
#[ignore = "Requires isolated CNMBPLAYER_ASSET_DIR and Linux audio; collection responses are synthetic"]
async fn linux_collection_page_queue_favorites_and_cancellation() {
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    let root = assets::resolve_asset_root();
    assert!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("cnmbplayer-collection-validation-")
    );
    assets::ensure_assets_ready().unwrap();
    let mut config = crate::data::config::Config::default();
    config.cache.path = Some(root.join("cache").display().to_string());
    config.cache.clean_on_startup = false;
    config.playback_memory = true;
    let theme = crate::data::theme_loader::ThemeLoader::load(&config.theme).unwrap();
    let mut app = App::new(config, theme).await.unwrap();
    app.show_bili_tracks("video".into(), vec![load().tracks[0].clone()], Page::Search);
    app.browse.playlist.bili_collection = Some(reference());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 35)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let (rect, _) = app
        .bili_collections
        .hits
        .iter()
        .find(|(_, action)| matches!(action, CollectionAction::Open))
        .copied()
        .unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    })
    .await;
    assert!(app.browse.playlist.is_bili_collection);
    complete(&mut app, load());
    settle(&mut app).await;
    assert_eq!(app.browse.playlist.tracks.len(), 3);
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    assert_eq!(app.bili_collections.hits.len(), 3);
    app.handle_playlist_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL))
        .await;
    app.flush_persistence().unwrap();
    assert_eq!(CollectionFavorites::load().collections.len(), 1);
    assert_eq!(app.local_favorites.tracks.len(), 0);
    assert!(
        app.browse
            .home_sidebar
            .created_playlists
            .iter()
            .any(|p| p.id.as_deref() == Some("bili-collection:42"))
    );
    let mut netease = load().tracks[0].playlist();
    netease.id = Some("12345".into());
    app.playback.playback_queue.push(
        super::super::playback_controller::PlaybackTrack::from_playlist_track(&netease).unwrap(),
    );
    app.handle_playlist_key(KeyEvent::new(
        KeyCode::Char('J'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .await;
    assert_eq!(app.playback.playback_queue.len(), 4);
    app.flush_persistence().unwrap();
    let memory = crate::data::playback_session::load().unwrap().unwrap();
    assert_eq!(memory.queue.len(), 4);
    assert_eq!(memory.queue[0].song_id, "12345");
    assert_eq!(memory.queue[2].song_id, "bili:BV1ReJD6DEJP:2");
    app.browse.playlist.focused_idx = 1;
    app.handle_playlist_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.playback.playback_index, Some(1));
    assert_eq!(
        app.playback.playback_queue_source_id.as_deref(),
        Some("bili-collection:42")
    );
    app.playback.cancel_pending_start();
    app.playback.audio_player.stop();
    app.handle_collection_action(CollectionAction::Refresh);
    let mut refreshed = load();
    refreshed.collection.title = "Updated collection".into();
    complete(&mut app, refreshed);
    settle(&mut app).await;
    app.flush_persistence().unwrap();
    assert_eq!(
        CollectionFavorites::load().collections[0].title,
        "Updated collection"
    );
    assert_eq!(app.playback.playback_queue.len(), 3);
    app.handle_collection_action(CollectionAction::Favorite);
    app.flush_persistence().unwrap();
    assert!(CollectionFavorites::load().collections.is_empty());
    assert_eq!(app.playback.playback_queue.len(), 3);
    app.open_bili_collection(reference());
    complete(&mut app, load());
    app.show_bili_tracks(
        "Unrelated page".into(),
        vec![load().tracks[0].clone()],
        Page::Search,
    );
    settle(&mut app).await;
    assert_eq!(app.browse.playlist.title, "Unrelated page");
    assert_eq!(app.browse.playlist.tracks.len(), 1);
    app.open_bili_collection(reference());
    app.handle_playlist_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert!(app.bili_collections.pending.is_none());
    eprintln!(
        "Collection toolbar, ordered parts, mixed queue, memory, whole-collection favorite/refresh/removal and stale/cancelled loads passed"
    );
}
