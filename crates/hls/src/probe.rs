//! Probing an HLS link: fetch the playlist, parse it, report variants and a file name.

use sluice_core::{Error, ErrorKind, ProbeInfo, RequestSpec, Result, TaskKind};
use url::Url;

use crate::{
    fetch::{self, build_headers, origin_of},
    playlist::{self, MAX_PLAYLIST_BYTES, MediaPlaylist, Playlist},
    tracks::{external_audio, hand_out, master_version, select, variant_id},
};

/// Fetches the playlist, validates it (including the best variant and its
/// separate audio, if any), and reports what the manager needs.
pub async fn probe(client: &reqwest::Client, request: &RequestSpec) -> Result<ProbeInfo> {
    let (initial, spec_headers) = origin_of(request)?;
    let headers = build_headers(&spec_headers, &initial, Some(&initial), None);
    let fetched = fetch::fetch_bytes(
        client,
        &initial,
        &headers,
        MAX_PLAYLIST_BYTES,
        "播放列表",
        None,
    )
    .await?;
    let final_url = fetched.final_url.clone();
    let playlist = playlist::parse(&fetched.body, &final_url)?;

    let mut info = ProbeInfo {
        kind: TaskKind::Hls,
        file_name: file_name_for(&initial, &final_url),
        total: None,
        resumable: true,
        content_type: fetched.content_type,
        etag: fetched.etag,
        last_modified: fetched.last_modified,
        variants: Vec::new(),
    };

    if let Playlist::Master(master) = &playlist {
        info.variants = master.variants_for_ui();
        let version = master_version(&final_url, &fetched.body);
        for (index, variant) in info.variants.iter_mut().enumerate() {
            variant.id = variant_id(index, &version);
        }
        hand_out(&info.variants);
        // Validate that the best variant is a real media playlist, so DRM and
        // live streams are reported at probe time.
        let automatic = select(master, None, None, None)?;
        let best = automatic.variant;
        let audio_uri = external_audio(automatic.track, best)?;
        // Re-filter headers for each child playlist URL against the original host.
        let video_headers = build_headers(&spec_headers, &best.uri, Some(&initial), None);
        fetch_media_playlist(client, &best.uri, &video_headers, None).await?;
        if let Some(audio_uri) = audio_uri {
            // A separate audio rendition must be fetchable too.
            let audio_headers = build_headers(&spec_headers, audio_uri, Some(&initial), None);
            fetch_media_playlist(client, audio_uri, &audio_headers, None).await?;
        }
    }

    Ok(info)
}

/// Fetches and parses one media playlist; a nested master playlist is rejected.
pub async fn fetch_media_playlist(
    client: &reqwest::Client,
    url: &Url,
    headers: &[(String, String)],
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<MediaPlaylist> {
    let fetched =
        fetch::fetch_bytes(client, url, headers, MAX_PLAYLIST_BYTES, "播放列表", cancel).await?;
    match playlist::parse(&fetched.body, &fetched.final_url)? {
        Playlist::Media(media) => Ok(media),
        Playlist::Master(_) => Err(Error::new(
            ErrorKind::InvalidInput,
            "无法解析播放列表：嵌套超过一层",
        )),
    }
}

/// File name from the address: the last path segment that is not a generic
/// playlist/index name, with the playlist extension replaced by `.mp4`. A
/// caller-supplied name takes precedence and is applied by the manager.
pub fn file_name_for(initial: &Url, final_url: &Url) -> String {
    match meaningful_segment(final_url).or_else(|| meaningful_segment(initial)) {
        Some(stem) => format!("{stem}.mp4"),
        None => "video.mp4".to_string(),
    }
}

/// Last path segment that is meaningful and safe as a file stem.
fn meaningful_segment(url: &Url) -> Option<String> {
    let segments: Vec<&str> = url
        .path_segments()
        .map(|segments| segments.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    for segment in segments.iter().rev() {
        let stem = segment.split('.').next().unwrap_or("");
        let stem = percent_decode(stem);
        let stem = stem.trim().trim_end_matches(['.', ' ']).to_string();
        if is_meaningful(&stem) {
            return Some(stem);
        }
    }
    None
}

fn is_meaningful(stem: &str) -> bool {
    if stem.is_empty() || stem.chars().count() > 80 {
        return false;
    }
    if stem.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    if stem.chars().any(|c| {
        c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) || stem == "."
        || stem == ".."
        || stem.contains("..")
    {
        return false;
    }
    let lower = stem.to_ascii_lowercase();
    const GENERIC: &[&str] = &[
        "index",
        "playlist",
        "master",
        "media",
        "manifest",
        "chunklist",
        "stream",
        "live",
        "hls",
        "video",
        "vod",
    ];
    if GENERIC.contains(&lower.as_str()) {
        return false;
    }
    !stem.chars().all(|c| c == '_' || c == '-')
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("test url")
    }

    #[test]
    fn name_prefers_address_segment() {
        assert_eq!(
            file_name_for(
                &url("http://h/a/b/holiday.m3u8?x=1"),
                &url("http://h/a/b/holiday.m3u8?x=1")
            ),
            "holiday.mp4"
        );
    }

    #[test]
    fn generic_index_is_skipped_for_a_meaningful_parent() {
        assert_eq!(
            file_name_for(
                &url("http://h/videos/talk-2024/master.m3u8"),
                &url("http://h/videos/talk-2024/master.m3u8")
            ),
            "talk-2024.mp4"
        );
        assert_eq!(
            file_name_for(
                &url("http://h/videos/talk-2024/index.m3u8"),
                &url("http://h/videos/talk-2024/index.m3u8")
            ),
            "talk-2024.mp4"
        );
    }

    #[test]
    fn redirect_changes_the_name_basis() {
        assert_eq!(
            file_name_for(
                &url("http://h/playlist.m3u8"),
                &url("http://cdn/lectures/week3/index.m3u8")
            ),
            "week3.mp4"
        );
    }

    #[test]
    fn all_generic_falls_back_to_video() {
        assert_eq!(
            file_name_for(&url("http://h/index.m3u8"), &url("http://h/index.m3u8")),
            "video.mp4"
        );
        assert_eq!(
            file_name_for(&url("http://h/12345.m3u8"), &url("http://h/12345.m3u8")),
            "video.mp4"
        );
        assert_eq!(
            file_name_for(&url("http://h/"), &url("http://h/")),
            "video.mp4"
        );
    }

    #[test]
    fn percent_encoded_names_are_decoded() {
        assert_eq!(
            file_name_for(
                &url("http://h/%E8%AF%BE%E7%A8%8B.m3u8"),
                &url("http://h/%E8%AF%BE%E7%A8%8B.m3u8")
            ),
            "课程.mp4"
        );
    }

    #[test]
    fn unsafe_segments_are_not_used() {
        // %2F decodes to a path separator; that segment is skipped.
        assert_eq!(
            file_name_for(
                &url("http://h/good/evil%2F..%2Fx.m3u8"),
                &url("http://h/good/evil%2F..%2Fx.m3u8")
            ),
            "good.mp4"
        );
        assert_eq!(
            file_name_for(&url("http://h/...m3u8"), &url("http://h/...m3u8")),
            "video.mp4"
        );
    }
}
