use super::*;

#[test]
fn wbi_known_signature_and_encoding() {
    let key = mixin("7cd084941338484aae1ad9425b84077c4932caff0ff746eab6f01bf08b70ac45").unwrap();
    assert_eq!(key, "ea1db124af3c7062474693fa704f4ff8");
    let params = BTreeMap::from([
        ("foo".into(), "114".into()),
        ("bar".into(), "514".into()),
        ("zab".into(), "1919810".into()),
    ]);
    assert_eq!(
        sign(params, &key, 1702204169),
        "bar=514&foo=114&wts=1702204169&zab=1919810&w_rid=8f6f2b5b3d485fe1886cec6a0be8c5d4"
    );
    let encoded = sign(
        BTreeMap::from([("q".into(), "中 文!'()*".into())]),
        "key",
        1,
    );
    assert!(encoded.starts_with("q=%E4%B8%AD%20%E6%96%87&wts=1&"));
    assert!(mixin("short").is_err());
}

#[test]
fn identifiers_links_and_cdn_hosts_are_scoped() {
    for input in [
        "BV1fE411i74u/",
        "av1234",
        "https://www.bilibili.com/video/BV1fE411i74u/?p=2",
        "https://b23.tv/abc",
    ] {
        assert!(is_video_input(input), "{input}");
    }
    for input in [
        "普通歌曲",
        "BV123",
        "https://bilibili.com.evil.test/video/BV1fE411i74u",
        "https://evil.test/BV1fE411i74u",
    ] {
        assert!(!is_video_input(input), "{input}");
    }
    assert_eq!(
        parse_id("bili:BV1fE411i74u:123").unwrap(),
        ("BV1fE411i74u", 123)
    );
    for id in [
        "123",
        "bili:BV1fE411i74u:0",
        "bili:../escape:1",
        "bili:BV1fE411i74u:123:456",
    ] {
        assert!(parse_id(id).is_err());
    }
    assert!(is_audio_url(
        "https://upos-sz-mirrorcos.bilivideo.com/audio.m4s?token=private"
    ));
    for url in [
        "http://upos.bilivideo.com/a",
        "https://bilivideo.com.evil.test/a",
        "https://bilibili.com/a",
    ] {
        assert!(!is_audio_url(url));
    }
}

#[test]
fn replacement_requires_title_and_similar_duration() {
    let mut video = BiliTrack {
        id: "bili-video:BV1fE411i74u".into(),
        title: "【完整版】夜曲 - 周杰伦".into(),
        artist: "UP".into(),
        album: String::new(),
        cover_url: None,
        duration_ms: 210000,
    };
    assert!(match_score("夜曲", 200000, &video).is_some());
    assert!(match_score("晴天", 200000, &video).is_none());
    video.duration_ms = 3600000;
    assert!(match_score("夜曲", 200000, &video).is_none());
    assert!(match_score("", 200000, &video).is_none());
}

#[test]
fn quality_preferences_remain_finite_and_roundtrip() {
    for quality in [
        BiliQuality::Highest,
        BiliQuality::Aac192,
        BiliQuality::Aac132,
        BiliQuality::Aac64,
    ] {
        assert_eq!(quality.cycle(1).cycle(-1), quality);
        assert_eq!(
            serde_json::from_str::<BiliQuality>(&serde_json::to_string(&quality).unwrap()).unwrap(),
            quality
        );
        for mask in 1..8 {
            let available: Vec<_> = [30280, 30232, 30216]
                .into_iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, id)| id)
                .collect();
            let selected = quality
                .candidates()
                .into_iter()
                .find(|id| available.contains(id))
                .unwrap();
            assert!(available.contains(&selected));
        }
    }
    assert_eq!(BiliQuality::Aac132.candidates(), [30232, 30216, 30280]);
    assert_eq!(BiliQuality::Aac64.candidates(), [30216, 30232, 30280]);
}

/// Explicitly invoked only for the user-authorized Linux smoke test.
#[compio::test]
#[ignore = "Requires Bilibili network and a Linux audio output device"]
async fn live_linux_bili_audio() {
    use super::super::cache_maintenance::CacheMaintenance;
    use super::super::player::{AudioPlayer, make_prepared_source};
    use super::super::streaming::{StreamingReader, StreamingReaderHandle};
    use rodio::Source;
    let client = BiliClient::new().unwrap();
    let tracks = client.video("BV1fE411i74u/").await.unwrap();
    eprintln!("Video: {} · {} parts", tracks[0].album, tracks.len());
    let url = client
        .resolve(&tracks[0].id, BiliQuality::Highest)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("cnmplayer-bili-smoke-{}", std::process::id()));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let mut config = crate::data::config::Config::default();
    config.cache.path = Some(root.display().to_string());
    config.cache.clean_on_startup = false;
    let maintenance = CacheMaintenance::new(config.cache.clone());
    let mut player = AudioPlayer::new(
        &config,
        maintenance.clone(),
        crate::render::wake::WakeSignal::default(),
    )
    .unwrap();
    let path = player.cached_song_path(&tracks[0].id, "bili-highest");
    let (progress_tx, progress_rx) = see::sync::channel((0, 0));
    let source = Box::new(
        || -> futures::future::LocalBoxFuture<'static, Result<String>> {
            Box::pin(async { bail!("Smoke-test URL expired") })
        },
    );
    let origin = super::super::streaming::Origin::new(
        client.http().clone(),
        None,
        Some(url),
        source,
        super::super::streaming::RetryPolicy::DEFAULT,
    );
    let reader = StreamingReader::new(origin, path.clone(), progress_tx, maintenance.clone())
        .await
        .unwrap();
    let handle = StreamingReaderHandle::from(&reader);
    let total = reader.total();
    let decoder = compio::runtime::spawn_blocking(move || {
        rodio::decoder::DecoderBuilder::new()
            .with_byte_len(total)
            .with_data(std::io::BufReader::new(reader))
            .build()
    })
    .await
    .unwrap()
    .unwrap();
    eprintln!(
        "AAC decode: {} Hz · {} channels · {:?}",
        decoder.sample_rate(),
        decoder.channels(),
        decoder.total_duration()
    );
    let duration = decoder.total_duration();
    let (eq, pcm, lufs, demand) = player.source_context();
    let source = make_prepared_source(decoder, eq, pcm, lufs, demand);
    player
        .play_prepared(
            source,
            Some(handle),
            duration,
            Some(progress_rx),
            maintenance.protect(path.clone()),
            false,
        )
        .unwrap();
    compio::time::sleep(Duration::from_secs(3)).await;
    assert!(player.playback_failure().is_none());
    assert!(player.display_position() > Duration::from_millis(500));
    eprintln!(
        "Linux audio output advanced to {:?}",
        player.display_position()
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    while !path.is_file() && Instant::now() < deadline {
        compio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(path.is_file(), "Streaming cache did not complete");
    player.stop();
    let cached_path = path.clone();
    let samples = compio::runtime::spawn_blocking(move || {
        let data = std::fs::read(cached_path).unwrap();
        let decoder = rodio::Decoder::new(std::io::Cursor::new(data)).unwrap();
        decoder.take(96000).count()
    })
    .await
    .unwrap();
    assert_eq!(samples, 96000);
    eprintln!("Completed cache decoded offline: {samples} PCM samples");
}

#[compio::test]
#[ignore = "Requires a live Bilibili guest search session"]
async fn live_bili_guest_search() {
    let client = BiliClient::new().unwrap();
    let (results, _) = client.search("RADWIMPS", 1).await.unwrap();
    assert!(!results.is_empty());
    eprintln!("Guest keyword search: {} results", results.len());
}

#[compio::test]
async fn signed_api_uses_account_cookies_then_guest_after_logout() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/signed", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                let mut buf = [0; 1024];
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
            }
            requests.push(String::from_utf8(bytes).unwrap());
            let body = r#"{"code":0,"data":{"ok":true}}"#;
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
        requests
    });
    let client = BiliClient::new().unwrap();
    let session = crate::data::bili_session::BiliSession {
        uid: 7,
        nickname: "Test".into(),
        cookies: BTreeMap::from([
            ("SESSDATA".into(), "synthetic-login".into()),
            ("DedeUserID".into(), "7".into()),
            ("bili_jct".into(), "csrf".into()),
        ]),
    };
    let login_cookie = session.cookie_header();
    client.auth.restore(session);
    client.cache.lock().wbi = Some(("test-key".into(), Instant::now(), login_cookie));
    let clone = client.clone();
    assert_eq!(
        clone.api_at(&endpoint, BTreeMap::new()).await.unwrap()["ok"],
        true
    );
    let directory =
        std::env::temp_dir().join(format!("cnmplayer-bili-api-cookie-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    client
        .auth
        .logout(
            directory.join("session.toml"),
            client.auth.begin_operation(),
        )
        .unwrap();
    std::fs::remove_dir(directory).unwrap();
    client.cache.lock().cookie = Some("buvid3=guest".into());
    client.cache.lock().wbi = Some(("test-key".into(), Instant::now(), "buvid3=guest".into()));
    assert_eq!(
        clone.api_at(&endpoint, BTreeMap::new()).await.unwrap()["ok"],
        true
    );
    let requests = server.join().unwrap();
    assert!(requests[0].contains("SESSDATA=synthetic-login"));
    assert!(requests[0].contains("w_rid="));
    assert!(requests[1].contains("buvid3=guest"));
    assert!(!requests[1].contains("SESSDATA"));
}
