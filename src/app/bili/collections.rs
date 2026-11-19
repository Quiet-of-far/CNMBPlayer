//! Multi-video UGC seasons. Membership order is kept before expanding video parts.
use super::{BiliClient, BiliTrack, valid_bv};
use anyhow::{Result, anyhow, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CollectionRef {
    pub id: u64,
    pub mid: u64,
    pub anchor_bvid: String,
    pub title: String,
    #[serde(default)]
    pub video_count: usize,
    pub cover_url: Option<String>,
}
impl CollectionRef {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.id > 0
                && self.mid > 0
                && valid_bv(&self.anchor_bvid)
                && !self.title.trim().is_empty(),
            "Invalid Bilibili collection"
        );
        Ok(())
    }
    pub(crate) fn source_id(&self) -> String {
        format!("bili-collection:{}", self.id)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CollectionLink {
    pub mid: u64,
    pub id: u64,
}
#[derive(Clone)]
pub(crate) struct CollectionLoad {
    pub collection: CollectionRef,
    pub tracks: Vec<BiliTrack>,
    pub videos: usize,
    pub skipped: Vec<String>,
}

pub(crate) fn collection_link(raw: &str) -> Option<CollectionLink> {
    let raw = raw.trim();
    let text = if raw.starts_with("https://") || raw.starts_with("http://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let url = url::Url::parse(&text).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let parts: Vec<_> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let param = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    let (mid, id) = match url.host_str()? {
        "space.bilibili.com"
            if parts.len() == 3
                && parts[1] == "lists"
                && param("type").as_deref() != Some("series") =>
        {
            (parts[0].parse().ok()?, parts[2].parse().ok()?)
        }
        "space.bilibili.com"
            if parts.len() == 3 && parts[1..] == ["channel", "collectiondetail"] =>
        {
            (parts[0].parse().ok()?, param("sid")?.parse().ok()?)
        }
        "www.bilibili.com" | "bilibili.com"
            if parts.len() == 3
                && parts[..2] == ["medialist", "play"]
                && param("business").as_deref() == Some("space_collection") =>
        {
            (parts[2].parse().ok()?, param("business_id")?.parse().ok()?)
        }
        _ => return None,
    };
    (mid > 0 && id > 0).then_some(CollectionLink { mid, id })
}

pub(super) fn collection_summary(data: &Value) -> Option<CollectionRef> {
    let season = data.get("ugc_season")?;
    let collection = CollectionRef {
        id: season["id"].as_u64()?,
        mid: season["mid"]
            .as_u64()
            .or_else(|| data.pointer("/owner/mid").and_then(Value::as_u64))?,
        anchor_bvid: data["bvid"].as_str()?.into(),
        title: season["title"].as_str()?.into(),
        video_count: season["ep_count"].as_u64()? as usize,
        cover_url: season["cover"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    collection.validate().ok()?;
    Some(collection)
}
fn season_members(data: &Value, expected: u64) -> Result<(CollectionRef, Vec<String>)> {
    let collection =
        collection_summary(data).ok_or_else(|| anyhow!("Video has no Bilibili collection"))?;
    ensure!(
        collection.id == expected,
        "Bilibili collection changed; reopen its link"
    );
    let season = &data["ugc_season"];
    let sections = season["sections"]
        .as_array()
        .ok_or_else(|| anyhow!("Bilibili collection has no sections"))?;
    let mut members = Vec::new();
    for section in sections {
        for episode in section["episodes"]
            .as_array()
            .ok_or_else(|| anyhow!("Incomplete Bilibili collection section"))?
        {
            let bv = episode["bvid"]
                .as_str()
                .filter(|s| valid_bv(s))
                .ok_or_else(|| anyhow!("Invalid collection member BV ID"))?;
            members.push(bv.to_string());
        }
    }
    let total = season["ep_count"]
        .as_u64()
        .ok_or_else(|| anyhow!("Bilibili collection count missing"))? as usize;
    ensure!(
        total > 0 && total == members.len(),
        "Incomplete Bilibili collection; retry later"
    );
    let mut seen = HashSet::new();
    members.retain(|bv| seen.insert(bv.clone()));
    Ok((collection, members))
}
fn archive_members(
    data: &Value,
    link: CollectionLink,
) -> Result<(String, Option<String>, usize, Vec<String>)> {
    ensure!(
        data.pointer("/meta/season_id").and_then(Value::as_u64) == Some(link.id)
            && data.pointer("/meta/mid").and_then(Value::as_u64) == Some(link.mid),
        "Bilibili collection identity mismatch"
    );
    let title = data
        .pointer("/meta/title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("Bilibili collection title missing"))?
        .to_string();
    let cover = data
        .pointer("/meta/cover")
        .and_then(Value::as_str)
        .map(str::to_string);
    let total = data
        .pointer("/page/total")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Bilibili collection count missing"))? as usize;
    let videos = data["archives"]
        .as_array()
        .ok_or_else(|| anyhow!("Bilibili collection member list missing"))?
        .iter()
        .map(|v| {
            v["bvid"]
                .as_str()
                .filter(|bv| valid_bv(bv))
                .map(str::to_string)
                .ok_or_else(|| anyhow!("Invalid collection member BV ID"))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((title, cover, total, videos))
}
impl BiliClient {
    async fn collection_view(&self, bv: &str) -> Result<Value> {
        ensure!(valid_bv(bv), "Invalid BV ID");
        self.api(
            "/x/web-interface/wbi/view",
            BTreeMap::from([("bvid".into(), bv.into())]),
        )
        .await
    }
    pub(crate) async fn collection_from_member(
        &self,
        collection: CollectionRef,
    ) -> Result<CollectionLoad> {
        collection.validate()?;
        let data = match self.collection_view(&collection.anchor_bvid).await {
            Ok(data) => data,
            Err(error)
                if error
                    .downcast_ref::<super::BiliApiError>()
                    .is_some_and(|e| matches!(e.0, -404 | -403 | 62002 | -10403)) =>
            {
                return self
                    .collection_from_link(CollectionLink {
                        mid: collection.mid,
                        id: collection.id,
                    })
                    .await;
            }
            Err(error) => return Err(error),
        };
        // The space API also handles members omitted by a truncated embedded season.
        let (reference, members) = match season_members(&data, collection.id) {
            Ok(value) => value,
            Err(_) => {
                return self
                    .collection_from_link(CollectionLink {
                        mid: collection.mid,
                        id: collection.id,
                    })
                    .await;
            }
        };
        self.expand_collection(reference, members).await
    }
    pub(crate) async fn collection_from_link(
        &self,
        link: CollectionLink,
    ) -> Result<CollectionLoad> {
        ensure!(
            link.mid > 0 && link.id > 0,
            "Invalid Bilibili collection link"
        );
        let (reference, members) = collection_pages(link, |page| async move {
            let params = BTreeMap::from([
                ("mid".into(), link.mid.to_string()),
                ("season_id".into(), link.id.to_string()),
                ("page_num".into(), page.to_string()),
                ("page_size".into(), "100".into()),
                ("sort_reverse".into(), "false".into()),
            ]);
            let data = self
                .api("/x/polymer/web-space/seasons_archives_list", params)
                .await?;
            Ok(data)
        })
        .await?;
        self.expand_collection(reference, members).await
    }
    async fn expand_collection(
        &self,
        collection: CollectionRef,
        members: Vec<String>,
    ) -> Result<CollectionLoad> {
        expand_members(
            collection,
            members,
            |bv| async move { self.video(&bv).await },
        )
        .await
    }
}
async fn collection_pages<F, Fut>(
    link: CollectionLink,
    fetch: F,
) -> Result<(CollectionRef, Vec<String>)>
where
    F: Fn(usize) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let mut page = 1_usize;
    let mut members = Vec::new();
    let mut seen = HashSet::new();
    let mut expected_total = None;
    let (title, cover) = loop {
        let data = fetch(page).await?;
        let (title, cover, total, bvs) = archive_members(&data, link)?;
        ensure!(
            expected_total.is_none_or(|old| old == total),
            "Bilibili collection changed during loading; refresh to retry"
        );
        expected_total = Some(total);
        let received = bvs.len();
        ensure!(
            total > 0 && received > 0,
            "Bilibili collection is empty or unavailable"
        );
        for bv in bvs {
            ensure!(
                seen.insert(bv.clone()),
                "Bilibili collection pagination repeated members"
            );
            members.push(bv);
        }
        ensure!(members.len() <= total, "Bilibili collection count mismatch");
        if members.len() == total {
            break (title, cover);
        }
        ensure!(
            received == 100,
            "Incomplete Bilibili collection page; refresh to retry"
        );
        page += 1;
    };
    let reference = CollectionRef {
        id: link.id,
        mid: link.mid,
        anchor_bvid: members[0].clone(),
        title,
        video_count: members.len(),
        cover_url: cover,
    };
    Ok((reference, members))
}
async fn expand_members<F, Fut>(
    collection: CollectionRef,
    members: Vec<String>,
    fetch: F,
) -> Result<CollectionLoad>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<Vec<BiliTrack>>>,
{
    let videos = members.len();
    let parts = stream::iter(members)
        .map(|bv| {
            let request = fetch(bv.clone());
            async move {
                match request.await {
                    Ok(tracks) => Ok((tracks, None)),
                    Err(error)
                        if error
                            .downcast_ref::<super::BiliApiError>()
                            .is_some_and(|e| matches!(e.0, -404 | -403 | 62002 | -10403)) =>
                    {
                        Ok((Vec::new(), Some(bv)))
                    }
                    Err(error) => Err(error),
                }
            }
        })
        .buffered(4)
        .try_collect::<Vec<_>>()
        .await?;
    let mut tracks = Vec::new();
    let mut skipped = Vec::new();
    for (mut part, missing) in parts {
        tracks.append(&mut part);
        if let Some(bv) = missing {
            skipped.push(bv);
        }
    }
    ensure!(
        !tracks.is_empty(),
        "Bilibili collection has no playable members"
    );
    Ok(CollectionLoad {
        collection,
        tracks,
        videos,
        skipped,
    })
}

#[cfg(test)]
mod tests;
