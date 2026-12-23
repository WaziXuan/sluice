//! Rendition resolution using the existing opaque variant field.

use sluice_core::{Error, ErrorKind, Result};
use url::Url;

use crate::playlist::{Fnv128, MasterPlaylist, MasterVariant, MediaEntry};

pub(crate) fn master_version(address: &Url, body: &[u8]) -> String {
    let mut digest = Fnv128::new();
    digest.write_str(address.as_str());
    digest.write(body);
    digest.finish()
}

pub(crate) fn variant_id(index: usize, version: &str) -> String {
    format!("v1:{index}:{version}")
}

pub(crate) struct Selection<'a> {
    pub index: usize,
    pub variant: &'a MasterVariant,
    pub track: Option<&'a MediaEntry>,
    pub explicit: bool,
    pub audio_only: bool,
}

pub(crate) fn select<'a>(
    master: &'a MasterPlaylist,
    selection: Option<&str>,
    version: Option<&str>,
) -> Result<Selection<'a>> {
    let (index, explicit_track) = match selection {
        None => (0, None),
        Some(id) if id.starts_with("v1:") => decode(id, version).ok_or_else(stale_selection)?,
        Some(id) => (id.parse().map_err(|_| stale_selection())?, None),
    };
    let variant = master.variants.get(index).ok_or_else(stale_selection)?;
    let automatic = automatic_audio(master, variant)?;
    let (track, audio_only) = match explicit_track {
        Some((index, audio_only)) => {
            let entry = master
                .media
                .get(index)
                .filter(|entry| {
                    entry.media_type == "AUDIO"
                        && variant.audio_group.as_deref() == Some(&entry.group_id)
                })
                .ok_or_else(stale_selection)?;
            if entry.uri.is_none() {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "无法选择：此内嵌音轨没有独立的播放列表",
                ));
            }
            (Some(entry), audio_only)
        }
        None => (automatic, false),
    };
    Ok(Selection {
        index,
        variant,
        track,
        explicit: explicit_track.is_some(),
        audio_only,
    })
}

fn decode(id: &str, version: Option<&str>) -> Option<(usize, Option<(usize, bool)>)> {
    let mut fields = id.strip_prefix("v1:")?.split(':');
    let position = fields.next()?.parse().ok()?;
    if Some(fields.next()?) != version {
        return None;
    }
    let track = match fields.next() {
        None => None,
        Some(mode @ ("av" | "audio")) => {
            if fields.next()? != "t1" {
                return None;
            }
            let index = fields.next()?.parse().ok()?;
            if fields.next()? != version? {
                return None;
            }
            Some((index, mode == "audio"))
        }
        Some(_) => return None,
    };
    fields.next().is_none().then_some((position, track))
}

pub(crate) fn stale_selection() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "无法下载：清晰度或音轨选择已失效，请重新选择",
    )
}

pub(crate) fn automatic_audio<'a>(
    master: &'a MasterPlaylist,
    variant: &MasterVariant,
) -> Result<Option<&'a MediaEntry>> {
    let Some(group) = variant.audio_group.as_deref() else {
        return Ok(None);
    };
    let mut candidates = master
        .media
        .iter()
        .filter(|entry| entry.media_type == "AUDIO" && entry.group_id == group);
    let first = candidates
        .next()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "无法下载：播放列表缺少音轨组"))?;
    let mut default = first.default.then_some(first);
    let mut auto = first.autoselect.then_some(first);
    for entry in candidates {
        if entry.default && default.replace(entry).is_some() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法下载：音轨组声明了多个默认音轨",
            ));
        }
        if entry.autoselect && auto.is_none() {
            auto = Some(entry);
        }
    }
    Ok(default.or(auto).or(Some(first)))
}

pub(crate) fn external_audio<'a>(
    entry: Option<&'a MediaEntry>,
    variant: &MasterVariant,
) -> Result<Option<&'a Url>> {
    let uri = entry.and_then(|entry| entry.uri.as_ref());
    if uri == Some(&variant.uri) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法下载：独立音轨与视频使用相同的播放列表",
        ));
    }
    Ok(uri)
}

// The selected rendition is part of the checkpoint even when two playlists
// reference the same pieces. Store only a digest of the selection.
pub(crate) fn checkpoint_scope(
    master: &Url,
    index: usize,
    variant: &MasterVariant,
    track: Option<&MediaEntry>,
) -> String {
    let mut digest = Fnv128::new();
    digest.write_str(master.as_str());
    digest.write_u64(index as u64);
    digest.write_str(variant.uri.as_str());
    digest.write_u64(variant.bandwidth);
    for field in [
        variant.audio_group.as_ref(),
        variant.subtitle_group.as_ref(),
        variant.codecs.as_ref(),
    ] {
        digest.write_str(field.map_or("", String::as_str));
    }
    if let Some((width, height)) = variant.resolution {
        digest.write_u64(u64::from(width));
        digest.write_u64(u64::from(height));
    }
    if let Some(track) = track {
        digest.write_str("audio");
        digest.write_str(track.name.as_deref().unwrap_or(""));
        digest.write_str(track.language.as_deref().unwrap_or(""));
        digest.write_str(track.uri.as_ref().map_or("", Url::as_str));
    }
    digest.finish()
}
