//! What is in a downloaded stream, as far as its first piece says it.

use std::path::Path;

use sluice_core::Result;
use tokio::io::AsyncReadExt;

use crate::join::StreamFiles;

const ENOUGH: u64 = 256 * 1024;
const PACKET: usize = 188;

/// Whether there is certainly no sound in it.
pub(crate) async fn is_silent(stream: &StreamFiles) -> Result<bool> {
    let head = head(stream).await?;
    if stream.is_fmp4 {
        return Ok(holds(&head, b"vide") && !holds(&head, b"soun"));
    }
    let types = stream_types(&head);
    let sound = |kind: &u8| {
        // MPEG audio, AAC, AC-3, E-AC-3 and private data, which can be any of them.
        matches!(kind, 0x03 | 0x04 | 0x06 | 0x0f | 0x11 | 0x81 | 0x87)
    };
    Ok(!types.is_empty() && !types.iter().any(sound))
}

/// The initialisation of a stream, or else the beginning of its first piece.
async fn head(stream: &StreamFiles) -> Result<Vec<u8>> {
    let first = stream.pieces.first();
    let map = first.and_then(|piece| stream.maps.get(piece.map?));
    let file: Option<&Path> = map.or(first.map(|piece| &piece.file)).map(AsRef::as_ref);
    match file {
        Some(file) => beginning(file).await,
        None => Ok(Vec::new()),
    }
}

pub(crate) async fn beginning(file: &Path) -> Result<Vec<u8>> {
    let mut head = Vec::new();
    let file = tokio::fs::File::open(file).await?;
    file.take(ENOUGH).read_to_end(&mut head).await?;
    Ok(head)
}

pub(crate) fn is_ts(data: &[u8]) -> bool {
    ts_start(data).is_some()
}

/// There may be a picture in front of it, as a disguise.
fn ts_start(data: &[u8]) -> Option<usize> {
    let is_start = |at: &usize| (0..3).all(|n| data.get(at + n * PACKET) == Some(&0x47));
    (0..data.len()).find(is_start)
}

fn holds(data: &[u8], name: &[u8]) -> bool {
    data.windows(name.len()).any(|part| part == name)
}

/// The kinds of streams that the first program table of a transport stream lists.
fn stream_types(data: &[u8]) -> Vec<u8> {
    let Some(start) = ts_start(data) else {
        return Vec::new();
    };
    data[start..]
        .chunks_exact(PACKET)
        .find_map(program_table)
        .unwrap_or_default()
}

fn program_table(packet: &[u8]) -> Option<Vec<u8>> {
    let begins = packet[1] & 0x40 != 0;
    let payload = match (packet[3] >> 4) & 3 {
        1 => &packet[4..],
        3 => packet.get(5 + usize::from(packet[4])..)?,
        _ => return None,
    };
    let table = payload.get(1 + usize::from(*payload.first()?)..)?;
    // Not the beginning of a picture, which starts with three fixed bytes.
    if !begins || payload.starts_with(&[0, 0, 1]) || table.first() != Some(&2) {
        return None;
    }
    let pair = |at: usize| {
        let pair = table.get(at..at + 2)?;
        Some(usize::from(pair[0] & 0xf) << 8 | usize::from(pair[1]))
    };
    let end = 3 + pair(1)?.checked_sub(4)?;
    let mut at = 12 + pair(10)?;
    let mut types = Vec::new();
    while at + 5 <= end {
        types.push(*table.get(at)?);
        at += 5 + pair(at + 3)?;
    }
    Some(types)
}
