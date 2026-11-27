use super::*;
use serde_json::json;
fn reference() -> CollectionRef {
    CollectionRef {
        id: 42,
        mid: 7,
        anchor_bvid: "BV1ReJD6DEJP".into(),
        title: "Collection".into(),
        video_count: 3,
        cover_url: None,
    }
}
fn track(bv: &str, cid: u64, title: &str) -> BiliTrack {
    BiliTrack {
        id: format!("bili:{bv}:{cid}"),
        title: title.into(),
        artist: "UP".into(),
        album: "video".into(),
        duration_ms: 1000,
        cover_url: None,
    }
}
#[test]
fn collection_links_are_scoped_and_series_are_not_misclassified() {
    for input in [
        "https://space.bilibili.com/7/lists/42?type=season",
        "space.bilibili.com/7/channel/collectiondetail?sid=42",
        "https://www.bilibili.com/medialist/play/7?business=space_collection&business_id=42",
    ] {
        assert_eq!(
            collection_link(input),
            Some(CollectionLink { mid: 7, id: 42 })
        );
    }
    for input in [
        "https://space.bilibili.com/7/lists/42?type=series",
        "https://space.bilibili.com.evil.test/7/lists/42",
        "https://user@space.bilibili.com/7/lists/42",
        "https://space.bilibili.com/0/lists/42",
        "https://www.bilibili.com/video/BV1ReJD6DEJP",
        "普通关键词",
    ] {
        assert!(collection_link(input).is_none(), "{input}");
    }
}
#[test]
fn embedded_sections_keep_order_and_incomplete_lists_fail() {
    let data = json!({"bvid":"BV1ReJD6DEJP","ugc_season":{"id":42,"mid":7,"title":"Collection","ep_count":3,"sections":[{"episodes":[{"bvid":"BV1UWhJ6jEG9"}]},{"episodes":[{"bvid":"BV1ReJD6DEJP"},{"bvid":"BV1E6hb64ELG"}]}]}});
    let (reference, items) = season_members(&data, 42).unwrap();
    assert_eq!(reference.id, 42);
    assert_eq!(items, vec!["BV1UWhJ6jEG9", "BV1ReJD6DEJP", "BV1E6hb64ELG"]);
    assert!(season_members(&data, 43).is_err());
    let mut bad = data.clone();
    bad["ugc_season"]["ep_count"] = 4.into();
    assert!(season_members(&bad, 42).is_err());
    let mut bad = data;
    bad["ugc_season"]["sections"][0]["episodes"][0]["bvid"] = "invalid".into();
    assert!(season_members(&bad, 42).is_err());
}
#[test]
fn archive_pages_require_matching_identity_and_valid_members() {
    let page = json!({"meta":{"mid":7,"season_id":42,"title":"Collection","cover":"https://example.test/cover.jpg"},"page":{"total":2},"archives":[{"bvid":"BV1ReJD6DEJP"},{"bvid":"BV1E6hb64ELG"}]});
    let (title, _, total, members) =
        archive_members(&page, CollectionLink { mid: 7, id: 42 }).unwrap();
    assert_eq!(title, "Collection");
    assert_eq!(total, 2);
    assert_eq!(members.len(), 2);
    assert!(archive_members(&page, CollectionLink { mid: 8, id: 42 }).is_err());
    let mut bad = page;
    bad["archives"][1]["bvid"] = "../invalid".into();
    assert!(archive_members(&bad, CollectionLink { mid: 7, id: 42 }).is_err());
}
#[compio::test]
async fn concurrent_expansion_preserves_video_and_part_order_and_skips_unavailable() {
    let members = vec![
        "BV1ReJD6DEJP".into(),
        "BV1UWhJ6jEG9".into(),
        "BV1E6hb64ELG".into(),
    ];
    let (release, gate) = futures::channel::oneshot::channel();
    let gate = std::cell::RefCell::new(Some(gate));
    let release = std::cell::RefCell::new(Some(release));
    let result = expand_members(reference(), members, |bv| {
        let wait = if bv == "BV1ReJD6DEJP" {
            gate.borrow_mut().take()
        } else {
            None
        };
        if bv == "BV1UWhJ6jEG9" {
            release.borrow_mut().take().unwrap().send(()).unwrap();
        }
        async move {
            if let Some(wait) = wait {
                wait.await.unwrap();
            }
            match bv.as_str() {
                "BV1ReJD6DEJP" => Ok(vec![track(&bv, 1, "P1"), track(&bv, 2, "P2")]),
                "BV1UWhJ6jEG9" => Err(super::super::BiliApiError(-404).into()),
                _ => Ok(vec![track(&bv, 3, "last")]),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        result
            .tracks
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        vec!["P1", "P2", "last"]
    );
    assert_eq!(result.skipped, vec!["BV1UWhJ6jEG9"]);
    assert_eq!(result.videos, 3);
}
#[compio::test]
async fn network_errors_and_all_unavailable_members_do_not_publish_partial_collections() {
    let members = vec!["BV1ReJD6DEJP".into()];
    assert!(
        expand_members(reference(), members.clone(), |_| async {
            Err(anyhow!("network timeout"))
        })
        .await
        .is_err()
    );
    assert!(
        expand_members(reference(), members, |_| async {
            Err(super::super::BiliApiError(-403).into())
        })
        .await
        .is_err()
    );
}
#[compio::test]
#[ignore = "Requires Bilibili public APIs for the user-provided sample"]
async fn live_collection_sample() {
    let client = BiliClient::new().unwrap();
    let details = client.video_details("BV1ReJD6DEJP").await.unwrap();
    let reference = details.collection.unwrap();
    assert_eq!(reference.id, 9148104);
    let from_video = client.collection_from_member(reference).await.unwrap();
    let playable_videos: std::collections::HashSet<_> = from_video
        .tracks
        .iter()
        .map(|track| super::super::parse_id(&track.id).unwrap().0)
        .collect();
    assert!(playable_videos.contains("BV1ReJD6DEJP"));
    assert_eq!(from_video.videos, from_video.collection.video_count);
    assert_eq!(
        from_video.videos,
        playable_videos.len() + from_video.skipped.len()
    );
    for track in from_video.tracks.iter().take(2) {
        assert!(super::super::is_audio_url(
            &client
                .resolve(&track.id, super::super::BiliQuality::Highest)
                .await
                .unwrap()
        ));
    }
    let from_link = client
        .collection_from_link(CollectionLink {
            mid: 1505799887,
            id: 9148104,
        })
        .await
        .unwrap();
    assert_eq!(from_link.skipped, from_video.skipped);
    assert_eq!(
        from_link.tracks.iter().map(|t| &t.id).collect::<Vec<_>>(),
        from_video.tracks.iter().map(|t| &t.id).collect::<Vec<_>>()
    );
    eprintln!(
        "Sample collection {}: {} videos, {} playable parts, {} skipped; member entry and collection URL have identical order",
        from_video.collection.title,
        from_video.videos,
        from_video.tracks.len(),
        from_video.skipped.len()
    );
}

#[compio::test]
async fn collection_pagination_loads_all_members_and_rejects_repeated_or_changed_pages() {
    let link = CollectionLink { mid: 7, id: 42 };
    let page = |number: usize, total: usize| {
        let start = (number - 1) * 100;
        json!({"meta":{"mid":7,"season_id":42,"title":"Collection"},"page":{"total":total},"archives":(start..(start+100).min(total)).map(|i|json!({"bvid":format!("BV1{i:09}")})).collect::<Vec<_>>()})
    };
    let (reference, members) = collection_pages(link, |n| {
        let value = page(n, 101);
        async move { Ok(value) }
    })
    .await
    .unwrap();
    assert_eq!(reference.video_count, 101);
    assert_eq!(members.len(), 101);
    assert_eq!(members[100], "BV1000000100");
    assert!(
        collection_pages(link, |_| {
            let value = page(1, 101);
            async move { Ok(value) }
        })
        .await
        .is_err()
    );
    assert!(
        collection_pages(link, |n| {
            let value = page(n, if n == 1 { 101 } else { 102 });
            async move { Ok(value) }
        })
        .await
        .is_err()
    );
}
