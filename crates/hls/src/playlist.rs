//! Pure m3u8 parsing: master playlists, media playlists, keys, maps, byte ranges.
//! Untrusted input: unknown tags are ignored, malformed attributes tolerated,
//! never panics.

use crate::{fetch::safe_url_of, local};
use std::collections::HashMap;

use sluice_core::{Error, ErrorKind, Result, Variant};
use url::Url;

pub const MAX_PLAYLIST_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_PIECES: usize = 100_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Playlist {
    Master(MasterPlaylist),
    Media(MediaPlaylist),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasterPlaylist {
    /// Best quality first.
    pub variants: Vec<MasterVariant>,
    /// `EXT-X-MEDIA` entries (independent audio renditions and the like).
    pub media: Vec<MediaEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasterVariant {
    pub uri: Url,
    pub bandwidth: u64,
    pub resolution: Option<(u32, u32)>,
    pub codecs: Option<String>,
    pub audio_group: Option<String>,
    pub subtitle_group: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaEntry {
    pub media_type: String,
    pub group_id: String,
    pub name: Option<String>,
    pub default: bool,
    pub autoselect: bool,
    pub forced: bool,
    pub language: Option<String>,
    pub uri: Option<Url>,
}

impl MasterPlaylist {
    /// Variant ids handed to the manager: the decimal index in the sorted list.
    pub fn variants_for_ui(&self) -> Vec<Variant> {
        self.variants
            .iter()
            .enumerate()
            .map(|(index, variant)| Variant {
                id: index.to_string(),
                bandwidth: variant.bandwidth,
                resolution: variant.resolution,
                codecs: variant.codecs.clone(),
            })
            .collect()
    }

    /// Legacy convenience projection for parser tests.
    #[cfg(test)]
    pub fn audio_playlist_uri(&self, variant: &MasterVariant) -> Option<Url> {
        let track = crate::tracks::automatic_audio(self, variant).ok()?;
        crate::tracks::external_audio(track, variant).cloned()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaPlaylist {
    pub pieces: Vec<Piece>,
    pub maps: Vec<MapSpec>,
    pub keys: Vec<KeySpec>,
    pub media_sequence: u64,
    pub endlist: bool,
    pub duration_secs: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub uri: Url,
    pub duration: f64,
    pub byte_range: Option<ByteRange>,
    /// Index into `MediaPlaylist::maps`; None for MPEG-TS pieces.
    pub map: Option<usize>,
    /// Index into `MediaPlaylist::keys`; None when not encrypted.
    pub key: Option<usize>,
    pub discontinuity: bool,
    /// `EXT-X-GAP`: the server says that it does not have this piece.
    pub gap: bool,
    /// Media sequence number of this piece.
    pub sequence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteRange {
    pub offset: u64,
    pub length: u64,
}

impl ByteRange {
    pub fn end(&self) -> Option<u64> {
        self.offset.checked_add(self.length).map(|next| next - 1)
    }
}

/// The last byte of the range, for the `Range` header.
pub fn range_header_value(range: ByteRange) -> Option<String> {
    range
        .end()
        .map(|end| format!("bytes={}-{}", range.offset, end))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MapSpec {
    pub uri: Url,
    pub byte_range: Option<ByteRange>,
    /// Active `EXT-X-KEY` when this `EXT-X-MAP` appeared (RFC 8216 §4.3.2.5).
    pub key: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeySpec {
    pub uri: Url,
    pub iv: Option<[u8; 16]>,
}

/// The IV for a piece whose key has no explicit IV: the media sequence number
/// as a 128-bit big-endian integer.
pub fn sequence_iv(sequence: u64) -> [u8; 16] {
    let mut iv = [0u8; 16];
    iv[8..].copy_from_slice(&sequence.to_be_bytes());
    iv
}

impl MediaPlaylist {
    pub fn is_fmp4(&self) -> bool {
        self.pieces.iter().any(|piece| piece.map.is_some())
    }

    /// Only ffmpeg can join pieces of different formats, or of fMP4 with a new time.
    pub fn needs_ffmpeg(&self) -> bool {
        let differ = |two: &[Piece]| {
            two[0].map != two[1].map || two[1].map.is_some() && two[1].discontinuity
        };
        self.pieces.windows(2).any(differ)
    }

    /// Digest of what the playlist is made of: names, lengths, order and encryption of
    /// the pieces. Hosts, folders and queries change with every signed link, so they are
    /// left out. Another fingerprint means that stored pieces cannot be used.
    pub fn fingerprint(&self) -> String {
        self.digest(|url| file_name(url).to_owned())
    }

    /// Digest that covers the whole addresses too, but for their queries. With the same
    /// one, stored pieces need no other proof.
    pub fn addresses(&self) -> String {
        self.digest(safe_url_of)
    }

    fn digest(&self, address: impl Fn(&Url) -> String) -> String {
        let mut hasher = Fnv128::new();
        hasher.write_u64(self.media_sequence);
        for map in &self.maps {
            hasher.write_str("map");
            hasher.write_str(&address(&map.uri));
            hasher.write_range(map.byte_range);
            hasher.write_u64(map.key.map_or(u64::MAX, |k| k as u64));
        }
        for key in &self.keys {
            hasher.write_str("key");
            hasher.write_str(&address(&key.uri));
            hasher.write_opt_iv(key.iv);
        }
        for piece in &self.pieces {
            hasher.write_str("p");
            hasher.write_str(&address(&piece.uri));
            hasher.write_u64(piece.duration.to_bits());
            hasher.write_range(piece.byte_range);
            hasher.write_u64(piece.map.map_or(u64::MAX, |m| m as u64));
            hasher.write_u64(piece.key.map_or(u64::MAX, |k| k as u64));
            hasher.write_u64(u64::from(piece.discontinuity));
        }
        hasher.finish()
    }
}

fn file_name(url: &Url) -> &str {
    url.path().rsplit('/').next().unwrap_or_default()
}

pub(crate) struct Fnv128(u128);

#[cfg(test)]
#[test]
fn track_checkpoint_rejects_changed_piece_duration() {
    let base = Url::parse("http://127.0.0.1/list.m3u8").expect("base");
    let fingerprint = |input: &[u8]| match parse(input, &base).expect("playlist") {
        Playlist::Media(media) => media.fingerprint(),
        Playlist::Master(_) => panic!("expected media playlist"),
    };
    assert!(
        fingerprint(b"#EXTM3U\n#EXTINF:1,\nsegment.ts\n#EXT-X-ENDLIST\n")
            != fingerprint(b"#EXTM3U\n#EXTINF:2,\nsegment.ts\n#EXT-X-ENDLIST\n")
    );
}

#[cfg(test)]
#[test]
fn track_master_rejects_malformed_bindings_and_resolves_quoted_values() {
    let base = Url::parse("http://127.0.0.1/redirected/final/master.m3u8").expect("base");
    let source = |tag: &str, group: &str| {
        format!(
            "#EXTM3U\n{tag}\n#EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO={group},SUBTITLES=\"s\"\n/v.m3u8\n"
        )
    };
    let normal = "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Audio, commentary = main\",URI=\"../a.m3u8\",DEFAULT=YES";
    for tag in [
        normal.replace("GROUP-ID=\"a\"", "GROUP-ID=a"),
        normal.replace("../a.m3u8", ""),
        normal.replace("DEFAULT=YES", "DEFAULT=YES,DEFAULT=NO"),
        normal.replace("../a.m3u8", "http://user@127.0.0.1/a.m3u8"),
        normal.replace("../a.m3u8", "file:///a"),
    ] {
        assert!(parse(source(&tag, "\"a\"").as_bytes(), &base).is_err());
    }
    assert!(parse(source(normal, "a").as_bytes(), &base).is_err());
    assert!(parse(source(normal, "\"\"").as_bytes(), &base).is_err());
    // A group that is not there: no track of another group is taken instead.
    let Playlist::Master(master) =
        parse(source(normal, "\"A\"").as_bytes(), &base).expect("master")
    else {
        panic!("expected master");
    };
    assert_eq!(
        crate::tracks::automatic_audio(&master, &master.variants[0]),
        Ok(None)
    );
    let ambiguous = format!(
        "{normal}\n{}",
        normal.replace("Audio, commentary = main", "Other")
    );
    let Playlist::Master(master) =
        parse(source(&ambiguous, "\"a\"").as_bytes(), &base).expect("master")
    else {
        panic!("expected master");
    };
    assert!(crate::tracks::automatic_audio(&master, &master.variants[0]).is_err());
    let subs = "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s\",NAME=\"Main\",URI=\"/sub.m3u8\",FORCED=YES\n\
        #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s\",NAME=\"Other\",URI=\"/other.m3u8\"";
    let Playlist::Master(master) = parse(
        source(&format!("{normal}\n{subs}"), "\"a\"").as_bytes(),
        &base,
    )
    .expect("master") else {
        panic!("expected master");
    };
    assert_eq!(
        master.media[0].name.as_deref(),
        Some("Audio, commentary = main")
    );
    assert_eq!(
        master.media[0].uri.as_ref().map(Url::path),
        Some("/redirected/a.m3u8")
    );
    assert_eq!(
        master.media[1].uri.as_ref().map(Url::path),
        Some("/sub.m3u8")
    );
    assert!(master.media[1].forced && !master.media[2].forced);
}

impl Fnv128 {
    pub(crate) fn new() -> Self {
        // FNV-1a 128-bit offset basis.
        Self(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d)
    }
    pub(crate) fn write(&mut self, bytes: &[u8]) {
        const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
        for byte in bytes {
            self.0 ^= u128::from(*byte);
            self.0 = self.0.wrapping_mul(PRIME);
        }
    }
    pub(crate) fn write_str(&mut self, s: &str) {
        self.write(&(s.len() as u64).to_le_bytes());
        self.write(s.as_bytes());
    }
    pub(crate) fn write_u64(&mut self, value: u64) {
        self.write(&value.to_le_bytes());
    }
    fn write_range(&mut self, range: Option<ByteRange>) {
        match range {
            None => self.write(&[0]),
            Some(range) => {
                self.write(&[1]);
                self.write_u64(range.offset);
                self.write_u64(range.length);
            }
        }
    }
    fn write_opt_iv(&mut self, iv: Option<[u8; 16]>) {
        match iv {
            None => self.write(&[0]),
            Some(iv) => {
                self.write(&[1]);
                self.write(&iv);
            }
        }
    }
    pub(crate) fn finish(&self) -> String {
        format!("{:032x}", self.0)
    }
}

/// Parses a playlist body fetched from `base` (the final URL after redirects).
/// Relative addresses are resolved against `base`.
pub fn parse(body: &[u8], base: &Url) -> Result<Playlist> {
    if body.len() > MAX_PLAYLIST_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法解析播放列表：内容超过 10 MiB",
        ));
    }
    let text = String::from_utf8_lossy(body);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut lines = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r').trim())
        .filter(|line| !line.is_empty());
    let Some(first) = lines.next() else {
        return Err(not_m3u8());
    };
    if first != "#EXTM3U" {
        return Err(not_m3u8());
    }
    let rest: Vec<&str> = lines.collect();
    if rest
        .iter()
        .any(|line| line.starts_with("#EXT-X-STREAM-INF"))
    {
        let master = parse_master(&rest, base)?;
        let sounds = master.media.iter().filter_map(|entry| entry.uri.as_ref());
        let mut named = master.variants.iter().map(|v| &v.uri).chain(sounds);
        named.try_for_each(|uri| local::check(base, uri))?;
        Ok(Playlist::Master(master))
    } else {
        let media = parse_media(&rest, base)?;
        let others = media.maps.iter().map(|map| &map.uri);
        let others = others.chain(media.keys.iter().map(|key| &key.uri));
        let mut named = media.pieces.iter().map(|piece| &piece.uri).chain(others);
        named.try_for_each(|uri| local::check(base, uri))?;
        Ok(Playlist::Media(media))
    }
}

fn not_m3u8() -> Error {
    Error::new(ErrorKind::InvalidInput, "无法解析播放列表：不是 m3u8 文件")
}

fn parse_media(lines: &[&str], base: &Url) -> Result<MediaPlaylist> {
    let mut media_sequence: u64 = 0;
    let mut pieces: Vec<Piece> = Vec::new();
    let mut maps: Vec<MapSpec> = Vec::new();
    let mut keys: Vec<KeySpec> = Vec::new();
    let mut map_indexes = HashMap::new();
    let mut key_indexes = HashMap::new();
    let mut current_map: Option<usize> = None;
    let mut current_key: Option<usize> = None;
    let mut pending_range: Option<(u64, Option<u64>)> = None;
    let mut pending_discontinuity = false;
    let mut pending_gap = false;
    let mut endlist = false;
    let mut duration = 0.0f64;
    let mut last_range_end: HashMap<String, u64> = HashMap::new();

    for line in lines {
        if let Some(tag) = line.strip_prefix('#') {
            let (name, value) = match tag.split_once(':') {
                Some((name, value)) => (name.trim(), value),
                None => (tag.trim(), ""),
            };
            match name {
                "EXTINF" => {
                    let secs = value
                        .split(',')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .parse::<f64>()
                        .unwrap_or(0.0);
                    duration = if secs.is_finite() && secs > 0.0 {
                        secs
                    } else {
                        0.0
                    };
                }
                "EXT-X-BYTERANGE" => {
                    pending_range = parse_byte_range(value);
                }
                "EXT-X-MAP" => {
                    let attrs = parse_attrs(value);
                    let Some(uri_text) = attr(&attrs, "URI") else {
                        return Err(Error::new(
                            ErrorKind::InvalidInput,
                            "无法解析播放列表：EXT-X-MAP 缺少 URI",
                        ));
                    };
                    let uri = resolve(base, uri_text)?;
                    let byte_range = attr(&attrs, "BYTERANGE").and_then(parse_byte_range).map(
                        |(length, offset)| ByteRange {
                            offset: offset.unwrap_or(0),
                            length,
                        },
                    );
                    if byte_range.is_some_and(|r| r.length == 0) {
                        return Err(Error::new(
                            ErrorKind::InvalidInput,
                            "无法解析播放列表：EXT-X-MAP 范围无效",
                        ));
                    }
                    let spec = MapSpec {
                        uri,
                        byte_range,
                        key: current_key,
                    };
                    current_map = Some(index_of(&mut maps, &mut map_indexes, spec));
                }
                "EXT-X-KEY" => {
                    let attrs = parse_attrs(value);
                    current_key = parse_key(&attrs, base, &mut keys, &mut key_indexes)?;
                }
                "EXT-X-MEDIA-SEQUENCE" => {
                    if let Ok(seq) = value.trim().parse::<u64>() {
                        media_sequence = seq;
                    }
                }
                "EXT-X-ENDLIST" => endlist = true,
                "EXT-X-DISCONTINUITY" => pending_discontinuity = true,
                "EXT-X-GAP" => pending_gap = true,
                _ => {}
            }
            continue;
        }

        // A URI line: one piece.
        if pieces.len() >= MAX_PIECES {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法解析播放列表：片段数量超过 10 万个",
            ));
        }
        let uri = resolve(base, line)?;
        let byte_range = match pending_range.take() {
            None => None,
            Some((length, None)) => {
                let offset = last_range_end.get(uri.as_str()).copied().unwrap_or(0);
                Some(ByteRange { offset, length })
            }
            Some((length, Some(offset))) => Some(ByteRange { offset, length }),
        };
        if let Some(range) = byte_range {
            if range.length == 0 || range.offset.checked_add(range.length).is_none() {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "无法解析播放列表：EXT-X-BYTERANGE 范围无效",
                ));
            }
            last_range_end.insert(uri.as_str().to_string(), range.offset + range.length);
        }
        let sequence = media_sequence
            .checked_add(pieces.len() as u64)
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidInput,
                    "无法解析播放列表：EXT-X-MEDIA-SEQUENCE 过大",
                )
            })?;
        pieces.push(Piece {
            uri,
            duration,
            byte_range,
            map: current_map,
            key: current_key,
            discontinuity: std::mem::take(&mut pending_discontinuity),
            gap: std::mem::take(&mut pending_gap),
            sequence,
        });
        duration = 0.0;
    }

    if !endlist {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法下载：不支持直播（播放列表没有 EXT-X-ENDLIST）",
        ));
    }
    if pieces.is_empty() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法解析播放列表：列表里没有片段",
        ));
    }
    let duration_secs = pieces.iter().map(|piece| piece.duration).sum();
    Ok(MediaPlaylist {
        pieces,
        maps,
        keys,
        media_sequence,
        endlist,
        duration_secs,
    })
}

fn check_key_method(attrs: &[(String, String)]) -> Result<bool> {
    let Some(method) = attr(attrs, "METHOD") else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法解析播放列表：EXT-X-KEY 缺少 METHOD",
        ));
    };
    if method.eq_ignore_ascii_case("NONE") {
        return Ok(false);
    }
    if !method.eq_ignore_ascii_case("AES-128") {
        // SAMPLE-AES and friends: DRM, never fetch the key.
        return Err(Error::new(
            ErrorKind::Protected,
            "无法下载：播放列表使用了不支持的加密或 DRM（只支持普通 AES-128）",
        ));
    }
    if let Some(format) = attr(attrs, "KEYFORMAT")
        && !format.eq_ignore_ascii_case("identity")
    {
        return Err(Error::new(
            ErrorKind::Protected,
            "无法下载：播放列表使用了不支持的密钥格式（DRM）",
        ));
    }
    Ok(true)
}

fn parse_key(
    attrs: &[(String, String)],
    base: &Url,
    keys: &mut Vec<KeySpec>,
    indexes: &mut HashMap<KeySpec, usize>,
) -> Result<Option<usize>> {
    if !check_key_method(attrs)? {
        return Ok(None);
    }
    let Some(uri_text) = attr(attrs, "URI") else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法解析播放列表：AES-128 密钥缺少 URI",
        ));
    };
    let uri = resolve(base, uri_text)?;
    let iv = match attr(attrs, "IV") {
        None => None,
        Some(text) => Some(
            parse_iv(text)
                .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "无法解析播放列表：IV 无效"))?,
        ),
    };
    Ok(Some(index_of(keys, indexes, KeySpec { uri, iv })))
}

/// Where `spec` is in `list`, added at the end when it is new. A playlist may name a
/// different key for each of its 100,000 pieces, so this must not search the list.
fn index_of<T: Clone + Eq + std::hash::Hash>(
    list: &mut Vec<T>,
    indexes: &mut HashMap<T, usize>,
    spec: T,
) -> usize {
    *indexes.entry(spec).or_insert_with_key(|spec| {
        list.push(spec.clone());
        list.len() - 1
    })
}

fn parse_master(lines: &[&str], base: &Url) -> Result<MasterPlaylist> {
    let mut variants: Vec<MasterVariant> = Vec::new();
    let mut media: Vec<MediaEntry> = Vec::new();
    let mut pending: Option<Vec<(String, String)>> = None;

    for line in lines {
        if let Some(tag) = line.strip_prefix('#') {
            let (name, value) = match tag.split_once(':') {
                Some((name, value)) => (name.trim(), value),
                None => (tag.trim(), ""),
            };
            match name {
                "EXT-X-STREAM-INF" => {
                    pending = Some(track_attrs(value, &["AUDIO"])?);
                }
                "EXT-X-MEDIA" => {
                    if let Some(entry) = parse_media_entry(value, base)? {
                        media.push(entry);
                    }
                }
                "EXT-X-SESSION-KEY" | "EXT-X-KEY" => {
                    let attrs = track_attrs(value, &["KEYFORMAT", "URI"])?;
                    let _ = check_key_method(&attrs)?;
                }
                _ => {}
            }
            continue;
        }
        let Some(attrs) = pending.take() else {
            continue;
        };
        // A variant whose address is unusable is skipped rather than fatal.
        let Ok(uri) = resolve(base, line) else {
            continue;
        };
        let bandwidth = attr(&attrs, "BANDWIDTH")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let resolution = attr(&attrs, "RESOLUTION").and_then(parse_resolution);
        let codecs = attr(&attrs, "CODECS")
            .map(str::to_string)
            .filter(|s| !s.is_empty());
        let audio_group = attr(&attrs, "AUDIO")
            .map(str::to_string)
            .filter(|s| !s.is_empty());
        variants.push(MasterVariant {
            uri,
            bandwidth,
            resolution,
            codecs,
            audio_group,
            subtitle_group: attr(&attrs, "SUBTITLES")
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        });
    }
    if variants.is_empty() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法解析播放列表：没有可下载的清晰度",
        ));
    }
    // Best quality first: larger picture first, then higher bandwidth.
    variants.sort_by(|a, b| {
        let area = |r: Option<(u32, u32)>| r.map_or(0u64, |(w, h)| u64::from(w) * u64::from(h));
        area(b.resolution)
            .cmp(&area(a.resolution))
            .then_with(|| b.bandwidth.cmp(&a.bandwidth))
    });
    Ok(MasterPlaylist { variants, media })
}

fn parse_media_entry(value: &str, base: &Url) -> Result<Option<MediaEntry>> {
    let attrs = track_attrs(value, &["GROUP-ID", "URI"])?;
    let Some(media_type) = attr(&attrs, "TYPE") else {
        return Ok(None);
    };
    let group_id = attr(&attrs, "GROUP-ID").unwrap_or("").to_string();
    let uri = match attr(&attrs, "URI") {
        None => None,
        Some(text) => Some(resolve(base, text).map_err(|_| {
            Error::new(
                ErrorKind::InvalidInput,
                "无法解析播放列表：EXT-X-MEDIA 的地址无效",
            )
        })?),
    };
    Ok(Some(MediaEntry {
        media_type: media_type.to_ascii_uppercase(),
        group_id,
        name: attr(&attrs, "NAME").map(str::to_string),
        default: attr(&attrs, "DEFAULT").is_some_and(|v| v.eq_ignore_ascii_case("YES")),
        autoselect: attr(&attrs, "AUTOSELECT").is_some_and(|v| v.eq_ignore_ascii_case("YES")),
        forced: attr(&attrs, "FORCED").is_some_and(|v| v.eq_ignore_ascii_case("YES")),
        language: attr(&attrs, "LANGUAGE").map(str::to_string),
        uri,
    }))
}

fn parse_resolution(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.trim().split_once(['x', 'X'])?;
    let w = w.trim().parse::<u32>().ok()?;
    let h = h.trim().parse::<u32>().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

fn parse_byte_range(value: &str) -> Option<(u64, Option<u64>)> {
    let value = value.trim();
    match value.split_once('@') {
        None => value.parse::<u64>().ok().map(|len| (len, None)),
        Some((len, offset)) => {
            let len = len.trim().parse::<u64>().ok()?;
            let offset = offset.trim().parse::<u64>().ok()?;
            Some((len, Some(offset)))
        }
    }
}

fn parse_iv(text: &str) -> Option<[u8; 16]> {
    let text = text.trim();
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    if hex.is_empty() || hex.len() > 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut nibbles = [0u8; 32];
    let start = 32 - hex.len();
    for (i, byte) in hex.bytes().enumerate() {
        nibbles[start + i] = (byte as char).to_digit(16)? as u8;
    }
    let mut out = [0u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = (nibbles[2 * i] << 4) | nibbles[2 * i + 1];
    }
    Some(out)
}

/// Resolves a relative address against `base`; only http and https are allowed.
fn resolve(base: &Url, reference: &str) -> Result<Url> {
    let reference = reference.trim();
    let joined = base
        .join(reference)
        .map_err(|_| Error::new(ErrorKind::InvalidInput, "无法解析播放列表：其中的地址无效"))?;
    if !matches!(joined.scheme(), "http" | "https") {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法解析播放列表：其中的地址不是 http 或 https",
        ));
    }
    if !joined.username().is_empty() || joined.password().is_some() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法解析播放列表：子地址包含登录信息",
        ));
    }
    Ok(joined)
}

/// The attributes of a rendition or variant. Those in `strict` decide what is downloaded
/// and have to be right; of the others, what cannot be read is left out.
fn track_attrs(mut input: &str, strict: &[&str]) -> Result<Vec<(String, String)>> {
    let invalid = || {
        Error::new(
            ErrorKind::InvalidInput,
            "无法解析播放列表：音轨或变体属性格式无效",
        )
    };
    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut keys = std::collections::HashSet::new();
    // The last value had no quotes, so that a comma may belong to it.
    let mut open = false;
    loop {
        input = input.trim_start_matches([',', ' ', '\t']);
        if input.is_empty() {
            return Ok(attrs);
        }
        let next = input.find(',').unwrap_or(input.len());
        let Some(equals) = input[..next].find('=') else {
            // The rest of `CODECS=avc1.42c01e,mp4a.40.2`.
            if let Some((_, value)) = attrs.last_mut().filter(|_| open) {
                value.push(',');
                value.push_str(input[..next].trim_end());
            }
            input = &input[next..];
            continue;
        };
        let key = input[..equals].trim().to_ascii_uppercase();
        let must = strict.contains(&key.as_str());
        let rest = input[equals + 1..].trim_start();
        let (value, tail, quoted) = match rest.strip_prefix('"') {
            Some(value) => {
                let (value, tail) = value.split_once('"').ok_or_else(invalid)?;
                (value, tail, true)
            }
            None => {
                let end = rest.find(',').unwrap_or(rest.len());
                (rest[..end].trim_end(), &rest[end..], false)
            }
        };
        let end = tail.find(',').unwrap_or(tail.len());
        let clean = tail[..end].trim().is_empty()
            && !key.is_empty()
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && (quoted || !value.contains(['=', '"']));
        if must && !(clean && quoted && !value.is_empty()) {
            return Err(invalid());
        }
        input = &tail[end..];
        open = false;
        if !clean || value.is_empty() {
            continue;
        }
        if !keys.insert(key.clone()) {
            return Err(invalid());
        }
        open = !quoted;
        attrs.push((key, value.to_string()));
    }
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// Parses an m3u8 attribute list: `KEY=VALUE,KEY="quoted,value"`.
fn parse_attrs(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        while i < len && matches!(bytes[i], b' ' | b'\t' | b',') {
            i += 1;
        }
        let key_start = i;
        while i < len && bytes[i] != b'=' && bytes[i] != b',' {
            i += 1;
        }
        let key = text[key_start..i].trim().to_ascii_uppercase();
        if i >= len || bytes[i] != b'=' {
            if !key.is_empty() {
                out.push((key, String::new()));
            } else {
                i += 1;
            }
            continue;
        }
        i += 1;
        let value = if i < len && bytes[i] == b'"' {
            i += 1;
            let start = i;
            while i < len && bytes[i] != b'"' {
                i += 1;
            }
            let value = text[start..i].to_string();
            if i < len {
                i += 1;
            }
            value
        } else {
            let start = i;
            while i < len && bytes[i] != b',' {
                i += 1;
            }
            text[start..i].trim().to_string()
        };
        if !key.is_empty() {
            out.push((key, value));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("http://127.0.0.1:8080/media/master.m3u8?token=secret").expect("base url")
    }

    fn media(body: &str) -> MediaPlaylist {
        match parse(body.as_bytes(), &base()) {
            Ok(Playlist::Media(playlist)) => playlist,
            other => panic!("expected media playlist, got {other:?}"),
        }
    }

    fn master(body: &str) -> MasterPlaylist {
        match parse(body.as_bytes(), &base()) {
            Ok(Playlist::Master(playlist)) => playlist,
            other => panic!("expected master playlist, got {other:?}"),
        }
    }

    #[test]
    fn rejects_non_playlists() {
        for body in [
            "",
            "hello",
            "<html>not a playlist</html>",
            "#EXTINF:1,\na.ts\n",
            "\u{feff}",
        ] {
            let err = parse(body.as_bytes(), &base()).expect_err(body);
            assert_eq!(err.kind, ErrorKind::InvalidInput, "{body:?}");
        }
    }

    #[test]
    fn tolerates_bom_and_crlf() {
        let body = "\u{feff}#EXTM3U\r\n#EXT-X-TARGETDURATION:2\r\n#EXTINF:1.5,\r\na.ts\r\n#EXT-X-ENDLIST\r\n";
        let playlist = media(body);
        assert_eq!(playlist.pieces.len(), 1);
        assert_eq!(
            playlist.pieces[0].uri.as_str(),
            "http://127.0.0.1:8080/media/a.ts"
        );
        assert!((playlist.pieces[0].duration - 1.5).abs() < 1e-9);
        assert_eq!(playlist.pieces[0].sequence, 0);
    }

    #[test]
    fn ignores_unknown_tags_and_comments() {
        let body = "#EXTM3U\n# a comment\n#EXT-X-VERSION:3\n#EXT-X-FUTURE-TAG:A=B,C=\"d\"\n#EXT-X-PROGRAM-DATE-TIME:2024-01-01T00:00:00Z\n#EXT-X-BITRATE:1234\n#EXTINF:1,\n#EXT-X-GAP\nseg.ts\n#EXT-X-ENDLIST\n";
        let playlist = media(body);
        assert_eq!(playlist.pieces.len(), 1);
        assert_eq!(playlist.pieces[0].uri.path(), "/media/seg.ts");
    }

    #[test]
    fn gap_marks_one_piece() {
        let playlist = media(
            "#EXTM3U\n#EXTINF:1,\na.ts\n#EXT-X-GAP\n#EXTINF:1,\nb.ts\n#EXTINF:1,\nc.ts\n#EXT-X-ENDLIST\n",
        );
        let gaps: Vec<bool> = playlist.pieces.iter().map(|piece| piece.gap).collect();
        assert_eq!(gaps, [false, true, false]);
    }

    #[test]
    fn relative_addresses_resolve_against_base() {
        let playlist = media(
            "#EXTM3U\n#EXTINF:1,\n../other/./a.ts\n#EXTINF:1,\n/sub/b.ts\n#EXTINF:1,\nhttp://cdn.test/c.ts?x=1\n#EXT-X-ENDLIST\n",
        );
        assert_eq!(
            playlist.pieces[0].uri.as_str(),
            "http://127.0.0.1:8080/other/a.ts"
        );
        assert_eq!(
            playlist.pieces[1].uri.as_str(),
            "http://127.0.0.1:8080/sub/b.ts"
        );
        assert_eq!(playlist.pieces[2].uri.as_str(), "http://cdn.test/c.ts?x=1");
    }

    #[test]
    fn rejects_other_schemes() {
        for bad in [
            "ftp://host/a.ts",
            "file:///c:/a.ts",
            "data:text/plain;base64,AA==",
            "javascript:alert(1)",
        ] {
            let body = format!("#EXTM3U\n#EXTINF:1,\n{bad}\n#EXT-X-ENDLIST\n");
            let err = parse(body.as_bytes(), &base()).expect_err(bad);
            assert_eq!(err.kind, ErrorKind::InvalidInput, "{bad}");
        }
    }

    #[test]
    fn live_playlist_is_rejected() {
        let err =
            parse(b"#EXTM3U\n#EXTINF:1,\na.ts\n#EXTINF:1,\nb.ts\n", &base()).expect_err("live");
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        assert!(err.message.contains("直播"), "{}", err.message);
    }

    #[test]
    fn media_sequence_numbers_pieces() {
        let playlist = media(
            "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:41\n#EXTINF:1,\na.ts\n#EXTINF:1,\nb.ts\n#EXT-X-ENDLIST\n",
        );
        assert_eq!(playlist.media_sequence, 41);
        assert_eq!(playlist.pieces[0].sequence, 41);
        assert_eq!(playlist.pieces[1].sequence, 42);
        // A bad media sequence number is ignored instead of guessed.
        let playlist =
            media("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:soon\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n");
        assert_eq!(playlist.pieces[0].sequence, 0);
    }

    #[test]
    fn byte_ranges_take_explicit_and_implicit_offsets() {
        let playlist = media(
            "#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:100@10\na.ts\n#EXTINF:1,\n#EXT-X-BYTERANGE:50\na.ts\n#EXTINF:1,\n#EXT-X-BYTERANGE:20\nb.ts\n#EXTINF:1,\nc.ts\n#EXT-X-ENDLIST\n",
        );
        assert_eq!(
            playlist.pieces[0].byte_range,
            Some(ByteRange {
                offset: 10,
                length: 100
            })
        );
        assert_eq!(
            playlist.pieces[1].byte_range,
            Some(ByteRange {
                offset: 110,
                length: 50
            })
        );
        assert_eq!(
            playlist.pieces[2].byte_range,
            Some(ByteRange {
                offset: 0,
                length: 20
            })
        );
        assert_eq!(playlist.pieces[3].byte_range, None);
    }

    #[test]
    fn malformed_byte_range_is_ignored() {
        let playlist = media("#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:abc@x\na.ts\n#EXT-X-ENDLIST\n");
        assert_eq!(playlist.pieces[0].byte_range, None);
    }

    #[test]
    fn fmp4_map_applies_to_following_pieces() {
        let playlist = media(
            "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:1,\na.m4s\n#EXTINF:1,\nb.m4s\n#EXT-X-ENDLIST\n",
        );
        assert!(playlist.is_fmp4());
        assert_eq!(playlist.maps.len(), 1);
        assert_eq!(
            playlist.maps[0].uri.as_str(),
            "http://127.0.0.1:8080/media/init.mp4"
        );
        assert_eq!(playlist.pieces[0].map, Some(0));
        assert_eq!(playlist.pieces[1].map, Some(0));
    }

    #[test]
    fn map_change_is_detected() {
        let playlist = media(
            "#EXTM3U\n#EXT-X-MAP:URI=\"init1.mp4\"\n#EXTINF:1,\na.m4s\n#EXT-X-MAP:URI=\"init2.mp4\"\n#EXTINF:1,\nb.m4s\n#EXT-X-ENDLIST\n",
        );
        assert_eq!(playlist.maps.len(), 2);
        assert_eq!(playlist.pieces[0].map, Some(0));
        assert_eq!(playlist.pieces[1].map, Some(1));
    }

    #[test]
    fn map_with_byte_range_is_parsed() {
        let playlist = media(
            "#EXTM3U\n#EXT-X-MAP:URI=\"all.mp4\",BYTERANGE=\"500@100\"\n#EXTINF:1,\na.m4s\n#EXT-X-ENDLIST\n",
        );
        assert_eq!(
            playlist.maps[0].byte_range,
            Some(ByteRange {
                offset: 100,
                length: 500
            })
        );
    }

    #[test]
    fn discontinuity_is_marked() {
        let playlist = media(
            "#EXTM3U\n#EXTINF:1,\na.ts\n#EXT-X-DISCONTINUITY\n#EXTINF:1,\nb.ts\n#EXTINF:1,\nc.ts\n#EXT-X-ENDLIST\n",
        );
        assert!(!playlist.pieces[0].discontinuity);
        assert!(playlist.pieces[1].discontinuity);
        assert!(!playlist.pieces[2].discontinuity);
    }

    #[test]
    fn key_none_leaves_pieces_clear() {
        let playlist = media("#EXTM3U\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n");
        assert!(playlist.keys.is_empty());
        assert_eq!(playlist.pieces[0].key, None);
    }

    #[test]
    fn aes128_key_with_and_without_iv() {
        let playlist = media(
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x0102030405060708090a0b0c0d0e0f10\n#EXTINF:1,\na.ts\n#EXT-X-KEY:METHOD=AES-128,URI=\"/keys/k2\",KEYFORMAT=\"identity\"\n#EXTINF:1,\nb.ts\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:1,\nc.ts\n#EXT-X-ENDLIST\n",
        );
        assert_eq!(playlist.keys.len(), 2);
        assert_eq!(
            playlist.keys[0].uri.as_str(),
            "http://127.0.0.1:8080/media/key.bin"
        );
        assert_eq!(
            playlist.keys[0].iv,
            Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16])
        );
        assert_eq!(
            playlist.keys[1].uri.as_str(),
            "http://127.0.0.1:8080/keys/k2"
        );
        assert_eq!(playlist.keys[1].iv, None);
        assert_eq!(playlist.pieces[0].key, Some(0));
        assert_eq!(playlist.pieces[1].key, Some(1));
        assert_eq!(playlist.pieces[2].key, None);
    }

    #[test]
    fn short_iv_is_left_padded() {
        assert_eq!(
            parse_iv("0x1f"),
            Some({
                let mut iv = [0u8; 16];
                iv[15] = 0x1f;
                iv
            })
        );
        assert_eq!(parse_iv("0x"), None);
        assert_eq!(parse_iv("0xzz"), None);
        assert_eq!(parse_iv(&format!("0x{}", "a".repeat(33))), None);
        assert_eq!(parse_iv("1234"), None);
        // Non-ASCII must not panic on slicing.
        assert_eq!(parse_iv("0x中文"), None);
    }

    #[test]
    fn sequence_iv_is_big_endian() {
        let iv = sequence_iv(0x0102_0304_0506_0708);
        assert_eq!(&iv[..8], &[0u8; 8]);
        assert_eq!(&iv[8..], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(sequence_iv(0), [0u8; 16]);
    }

    #[test]
    fn sample_aes_and_drm_are_protected() {
        for key in [
            "METHOD=SAMPLE-AES,URI=\"k\"",
            "METHOD=SAMPLE-AES-CTR,URI=\"k\"",
            "METHOD=SAMPLE-AES-CENC,URI=\"k\"",
            "METHOD=AES-128,URI=\"skd://key\",KEYFORMAT=\"com.apple.streamingkeydelivery\"",
            "METHOD=AES-128,URI=\"k\",KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"",
            "METHOD=AES-128,URI=\"k\",KEYFORMAT=\"org.w3.clearkey\"",
        ] {
            let body = format!("#EXTM3U\n#EXT-X-KEY:{key}\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n");
            let err = parse(body.as_bytes(), &base()).expect_err(key);
            assert_eq!(err.kind, ErrorKind::Protected, "{key}");
            // Never echo a key URI (could be signed) in the message.
            assert!(!err.message.contains("skd://"), "{key}");
        }
    }

    #[test]
    fn broken_key_tag_is_invalid_input() {
        for key in [
            "METHOD=AES-128",
            "METHOD=AES-128,URI=\"ftp://x/k\"",
            "METHOD=AES-128,URI=\"k\",IV=zz",
            "URI=\"k\"",
            "",
        ] {
            let body = format!("#EXTM3U\n#EXT-X-KEY:{key}\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n");
            let err = parse(body.as_bytes(), &base()).expect_err(key);
            assert_eq!(err.kind, ErrorKind::InvalidInput, "{key}");
        }
    }

    #[test]
    fn master_parses_variants_best_first() {
        let playlist = master(
            "#EXTM3U\n\
             #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS=\"avc1.4d401e,mp4a.40.2\"\n\
             low/index.m3u8\n\
             #EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"aud\"\n\
             high/index.m3u8\n\
             #EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1280x720\n\
             mid/index.m3u8?token=abc\n",
        );
        assert_eq!(playlist.variants.len(), 3);
        let resolutions: Vec<_> = playlist.variants.iter().map(|v| v.resolution).collect();
        assert_eq!(
            resolutions,
            vec![Some((1920, 1080)), Some((1280, 720)), Some((640, 360))]
        );
        assert_eq!(playlist.variants[0].bandwidth, 3_000_000);
        assert_eq!(
            playlist.variants[0].uri.as_str(),
            "http://127.0.0.1:8080/media/high/index.m3u8"
        );
        assert_eq!(
            playlist.variants[0].codecs.as_deref(),
            Some("avc1.640028,mp4a.40.2")
        );
        assert_eq!(playlist.variants[0].audio_group.as_deref(), Some("aud"));
        assert_eq!(playlist.variants[2].resolution, Some((640, 360)));
        assert_eq!(
            playlist.variants[2].codecs.as_deref(),
            Some("avc1.4d401e,mp4a.40.2")
        );
        let ui = playlist.variants_for_ui();
        assert_eq!(ui.len(), 3);
        assert_eq!(ui[0].id, "0");
        assert_eq!(ui[0].resolution, Some((1920, 1080)));
    }

    #[test]
    fn master_same_resolution_sorts_by_bandwidth() {
        let playlist = master(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000,RESOLUTION=1280x720\nlo.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2000,RESOLUTION=1280x720\nhi.m3u8\n",
        );
        assert_eq!(playlist.variants[0].uri.path(), "/media/hi.m3u8");
        assert_eq!(playlist.variants[1].uri.path(), "/media/lo.m3u8");
    }

    #[test]
    fn master_skips_broken_variants_and_tolerates_junk() {
        let playlist = master(
            "#EXTM3U\n\
             #EXT-X-STREAM-INF:BANDWIDTH=notanumber,RESOLUTION=bogus\n\
             ftp://bad/v.m3u8\n\
             #EXT-X-STREAM-INF:BANDWIDTH=500\n\
             \n\
             good.m3u8\n\
             #EXT-X-STREAM-INF:BANDWIDTH=600\n\
             #EXT-X-ENDLIST\n",
        );
        assert_eq!(playlist.variants.len(), 1);
        assert_eq!(playlist.variants[0].uri.path(), "/media/good.m3u8");
        assert_eq!(playlist.variants[0].bandwidth, 500);
        assert_eq!(playlist.variants[0].resolution, None);
        assert_eq!(playlist.variants[0].codecs, None);
    }

    #[test]
    fn master_without_variants_is_rejected() {
        let err =
            parse(b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n\n", &base()).expect_err("no variants");
        assert_eq!(err.kind, ErrorKind::InvalidInput);
    }

    #[test]
    fn master_audio_group_is_found() {
        let playlist = master(
            "#EXTM3U\n\
             #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"zh\",LANGUAGE=\"zh\",DEFAULT=YES,URI=\"audio_zh.m3u8\"\n\
             #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"en\",LANGUAGE=\"en\",URI=\"audio_en.m3u8\"\n\
             #EXT-X-MEDIA:TYPE=CLOSED-CAPTIONS,GROUP-ID=\"cc\",NAME=\"CC1\"\n\
             #EXT-X-STREAM-INF:BANDWIDTH=1000,AUDIO=\"aud\"\n\
             video.m3u8\n\
             #EXT-X-STREAM-INF:BANDWIDTH=900\n\
             muxed.m3u8\n",
        );
        assert_eq!(playlist.media.len(), 3);
        assert_eq!(playlist.media[0].name.as_deref(), Some("zh"));
        assert!(playlist.media[0].default);
        assert!(!playlist.media[1].default);
        assert_eq!(playlist.media[1].language.as_deref(), Some("en"));
        assert!(playlist.media[2].uri.is_none());
        let video = playlist
            .variants
            .iter()
            .find(|v| v.audio_group.is_some())
            .expect("variant with audio group");
        let audio = playlist.audio_playlist_uri(video).expect("audio uri");
        assert_eq!(audio.as_str(), "http://127.0.0.1:8080/media/audio_zh.m3u8");
        let muxed = playlist
            .variants
            .iter()
            .find(|v| v.audio_group.is_none())
            .expect("muxed variant");
        assert_eq!(playlist.audio_playlist_uri(muxed), None);
    }

    #[test]
    fn master_forgives_what_does_not_matter() {
        for (media, variant) in [
            ("LANGUAGE=\"\"", "RESOLUTION=64x36"),
            ("NAME=Main", "RESOLUTION=64x36,"),
            ("LANGUAGE=\"en", "RESOLUTION=64x36,SUBTITLES=\"\""),
            ("CHANNELS=\"2\"x", "RESOLUTION=64x36,,NAME=\"a\"b,x y=1"),
        ] {
            let media = media.replace("\"en", "\"en\"");
            let list = master(&format!(
                "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,{media},GROUP-ID=\"a\",URI=\"a.m3u8\"\n\
                 #EXT-X-STREAM-INF:CODECS=avc1.42c01e,mp4a.40.2,{variant},AUDIO=\"a\"\nv.m3u8\n"
            ));
            let best = &list.variants[0];
            assert_eq!(best.resolution, Some((64, 36)), "{variant}");
            assert_eq!(best.codecs.as_deref(), Some("avc1.42c01e,mp4a.40.2"));
            assert!(list.audio_playlist_uri(best).is_some(), "{media}");
        }
        // The same playlist for both: the sound is in the video.
        let list = master(
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",URI=\"v.m3u8\"\n\
             #EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"a\"\nv.m3u8\n",
        );
        assert_eq!(list.audio_playlist_uri(&list.variants[0]), None);
    }

    #[test]
    fn master_audio_entry_with_bad_uri_is_rejected() {
        let err = parse(
            b"#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",URI=\"skd://x\"\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n",
            &base(),
        )
        .expect_err("bad audio uri");
        assert_eq!(err.kind, ErrorKind::InvalidInput);
    }

    #[test]
    fn attribute_parser_handles_quotes_commas_and_junk() {
        let attrs = parse_attrs("A=1,B=\"x,y\",C=\"\",D,E=\"unterminated");
        assert_eq!(attr(&attrs, "A"), Some("1"));
        assert_eq!(attr(&attrs, "B"), Some("x,y"));
        assert_eq!(attr(&attrs, "C"), Some(""));
        assert_eq!(attr(&attrs, "D"), Some(""));
        assert_eq!(attr(&attrs, "E"), Some("unterminated"));
        assert_eq!(attr(&attrs, "F"), None);
        assert!(parse_attrs(",,,==,=").iter().all(|(k, _)| !k.is_empty()));
        // Non-ASCII input must not panic on byte slicing.
        let attrs = parse_attrs("NAME=\"中文,名字\",OTHER=值");
        assert_eq!(attr(&attrs, "NAME"), Some("中文,名字"));
        assert_eq!(attr(&attrs, "OTHER"), Some("值"));
    }

    #[test]
    fn truncated_and_garbage_inputs_never_panic() {
        let cases: &[&str] = &[
            "#EXTM3U",
            "#EXTM3U\n",
            "#EXTM3U\n#EXTINF:",
            "#EXTM3U\n#EXTINF:,,\n",
            "#EXTM3U\n#EXTINF:NaN,\na.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXTINF:inf,\na.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-BYTERANGE:\na.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-BYTERANGE:18446744073709551615@18446744073709551615\na.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-MAP:\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-MAP:URI=\"\"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-KEY\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"\"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:-1\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:18446744073709551615\n#EXTINF:1,\na.ts\n#EXTINF:1,\nb.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-STREAM-INF:\n",
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,RESOLUTION=0x0,CODECS=\n\n\n",
            "#EXTM3U\n#EXT-X-MEDIA:\n#EXT-X-MEDIA:TYPE=AUDIO\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n",
            "#EXTM3U\r\r\nnonsense",
            "\u{fffd}\u{0}\u{1}",
            "#EXTM3U\n#EXT-X-ENDLIST\n#EXT-X-ENDLIST\n",
        ];
        for case in cases {
            let _ = parse(case.as_bytes(), &base());
        }
    }

    #[test]
    fn binary_garbage_does_not_panic() {
        let mut body = b"\xff\xfe\x00#EXTM3U\n".to_vec();
        body.extend((0u8..=255).cycle().take(4096));
        let _ = parse(&body, &base());
    }

    #[test]
    fn oversized_playlist_is_rejected() {
        let body = vec![b'#'; MAX_PLAYLIST_BYTES + 1];
        let err = parse(&body, &base()).expect_err("too big");
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        assert!(err.message.contains("10 MiB"));
    }

    #[test]
    fn too_many_pieces_is_rejected() {
        let mut body = String::from("#EXTM3U\n");
        for _ in 0..=MAX_PIECES {
            body.push_str("#EXTINF:1,\na.ts\n");
        }
        body.push_str("#EXT-X-ENDLIST\n");
        let err = parse(body.as_bytes(), &base()).expect_err("too many");
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        assert!(err.message.contains("10 万"));
    }

    #[test]
    fn fingerprint_ignores_hosts_folders_and_queries_but_not_names() {
        let a = media("#EXTM3U\n#EXTINF:1,\na.ts?token=one\n#EXTINF:1,\nb.ts\n#EXT-X-ENDLIST\n");
        let b = media("#EXTM3U\n#EXTINF:1,\na.ts?token=two\n#EXTINF:1,\nb.ts\n#EXT-X-ENDLIST\n");
        let c = media("#EXTM3U\n#EXTINF:1,\na.ts\n#EXTINF:1,\nc.ts\n#EXT-X-ENDLIST\n");
        let d = media(
            "#EXTM3U\n#EXTINF:1,\nhttp://cdn2.test/x1/a.ts\n#EXTINF:1,\n/x2/b.ts\n#EXT-X-ENDLIST\n",
        );
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_eq!(a.fingerprint(), d.fingerprint());
        assert_ne!(a.fingerprint(), c.fingerprint());
        assert_eq!(a.addresses(), b.addresses());
        assert_ne!(a.addresses(), d.addresses());
        assert_eq!(a.fingerprint().len(), 32);
        assert!(!a.fingerprint().contains("token"));
        let keyed = media(
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k1\"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
        );
        let keyed2 = media(
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k2\"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
        );
        assert_ne!(keyed.fingerprint(), keyed2.fingerprint());
        assert_ne!(a.fingerprint(), keyed.fingerprint());
    }

    #[test]
    fn fingerprint_changes_when_media_sequence_changes() {
        let a = media("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:0\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n");
        let b = media("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n");
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn master_session_key_drm_is_rejected() {
        let sample_aes = b"#EXTM3U\n\
            #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"skd://drm\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1000000\nv.m3u8\n";
        let err = parse(sample_aes, &base()).expect_err("DRM session key must fail");
        assert_eq!(err.kind, ErrorKind::Protected);

        let identity = b"#EXTM3U\n\
            #EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k.bin\",KEYFORMAT=\"identity\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1000000\nv.m3u8\n";
        assert!(matches!(parse(identity, &base()), Ok(Playlist::Master(_))));
    }
}
