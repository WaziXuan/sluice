//! Rendition resolution using the existing opaque variant field.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use sluice_core::{Error, ErrorKind, Result, Variant};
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
    pub variant: &'a MasterVariant,
    pub track: Option<&'a MediaEntry>,
    pub explicit: bool,
    pub audio_only: bool,
}

/// What a choice stands for. Some servers write a new session into every answer, which
/// makes all ids stale although the qualities are the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Quality {
    bandwidth: u64,
    resolution: Option<(u32, u32)>,
    codecs: Option<String>,
    /// Name and language of the sound, when that was chosen too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    track: Option<(Option<String>, Option<String>)>,
    #[serde(default)]
    audio_only: bool,
}

impl Quality {
    pub fn of(selection: &Selection<'_>) -> Self {
        let variant = selection.variant;
        let track = selection.track.filter(|_| selection.explicit);
        Self {
            bandwidth: variant.bandwidth,
            resolution: variant.resolution,
            codecs: variant.codecs.clone(),
            track: track.map(|track| (track.name.clone(), track.language.clone())),
            audio_only: selection.audio_only,
        }
    }

    /// What `id` stood for when it was handed out: in `choices`, or lately at all. The
    /// ids of the choices say nothing about sound.
    pub fn known(id: &str, choices: &[Variant]) -> Option<Self> {
        let handed_out = HANDED_OUT.lock().unwrap_or_else(PoisonError::into_inner);
        let choice = choices
            .iter()
            .chain(handed_out.iter())
            .find(|choice| choice.id == id)?;
        Some(Self {
            bandwidth: choice.bandwidth,
            resolution: choice.resolution,
            codecs: choice.codecs.clone(),
            track: None,
            audio_only: false,
        })
    }

    /// The same choice in a new answer, if there is exactly one.
    fn find(&self, master: &MasterPlaylist) -> Option<(usize, Option<(usize, bool)>)> {
        let index = only(master.variants.iter().map(|variant| {
            variant.bandwidth == self.bandwidth
                && variant.resolution == self.resolution
                && variant.codecs == self.codecs
        }))?;
        let Some((name, language)) = &self.track else {
            return Some((index, None));
        };
        let group = master.variants[index].audio_group.as_deref();
        let track = only(master.media.iter().map(|entry| {
            entry.media_type == "AUDIO"
                && Some(entry.group_id.as_str()) == group
                && entry.name == *name
                && entry.language == *language
        }))?;
        Some((index, Some((track, self.audio_only))))
    }
}

/// The choices of the last playlists. The New download window asks for them before there
/// is a task, and the task then only gets the id.
static HANDED_OUT: Mutex<VecDeque<Variant>> = Mutex::new(VecDeque::new());
const MOST_HANDED_OUT: usize = 500;

pub(crate) fn hand_out(choices: &[Variant]) {
    let mut handed_out = HANDED_OUT.lock().unwrap_or_else(PoisonError::into_inner);
    for choice in choices.iter().take(MOST_HANDED_OUT) {
        if handed_out.iter().any(|known| known.id == choice.id) {
            continue;
        }
        if handed_out.len() == MOST_HANDED_OUT {
            handed_out.pop_front();
        }
        handed_out.push_back(choice.clone());
    }
}

/// The place of the only `true`.
fn only(mut matches: impl Iterator<Item = bool>) -> Option<usize> {
    let index = matches.position(|found| found)?;
    (!matches.any(|found| found)).then_some(index)
}

/// `known` is what the id stands for, used when the playlist has new ids.
pub(crate) fn select<'a>(
    master: &'a MasterPlaylist,
    selection: Option<&str>,
    version: Option<&str>,
    known: Option<&Quality>,
) -> Result<Selection<'a>> {
    let (index, explicit_track) = match selection {
        None => (0, None),
        Some(id) if id.starts_with("v1:") => decode(id, version)
            .or_else(|| known?.find(master))
            .ok_or_else(stale_selection)?,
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
// reference the same pieces. Its addresses are not: they change with signed links.
pub(crate) fn checkpoint_scope(variant: &MasterVariant, track: Option<&MediaEntry>) -> String {
    let mut digest = Fnv128::new();
    digest.write_u64(variant.bandwidth);
    for field in [variant.audio_group.as_ref(), variant.codecs.as_ref()] {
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
        digest.write_u64(u64::from(track.uri.is_some()));
    }
    digest.finish()
}
