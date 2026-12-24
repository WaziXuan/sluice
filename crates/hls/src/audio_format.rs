//! Identify locally downloaded audio that can be published by concatenation.

use std::path::{Path, PathBuf};

use sluice_core::{Error, ErrorKind, Result};
use tokio::io::{AsyncReadExt, BufReader};
use tokio_util::sync::CancellationToken;

use crate::fetch::cancelled_error;

#[derive(PartialEq, Eq)]
enum Format {
    Adts,
    TransportStream(Program),
}

pub(crate) async fn concatenation_extension(
    files: &[PathBuf],
    cancel: &CancellationToken,
) -> Result<Option<&'static str>> {
    let mut format = None;
    for path in files {
        let Some(current) = inspect(path, cancel).await? else {
            return Ok(None);
        };
        if format.as_ref().is_some_and(|first| *first != current) {
            return Ok(None);
        }
        format = Some(current);
    }
    Ok(format.map(|format| match format {
        Format::Adts => "aac",
        Format::TransportStream(_) => "ts",
    }))
}

fn read_error() -> Error {
    Error::new(ErrorKind::Io, "无法读取已下载的音频片段")
}

async fn inspect(path: &Path, cancel: &CancellationToken) -> Result<Option<Format>> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|_| read_error())?;
    // Bare AAC often has its time in a tag in front of it.
    let skipped = crate::join::skip_tags(&mut file).await;
    skipped.map_err(|_| read_error())?;
    let mut reader = BufReader::new(file);
    let mut first = [0];
    if reader.read(&mut first).await.map_err(|_| read_error())? == 0 {
        return Ok(None);
    }
    match first[0] {
        0xff => Ok(is_adts(reader, cancel).await?.then_some(Format::Adts)),
        0x47 => Ok(transport_stream(reader, cancel)
            .await?
            .map(Format::TransportStream)),
        _ => Ok(None),
    }
}

async fn is_adts(
    mut reader: BufReader<tokio::fs::File>,
    cancel: &CancellationToken,
) -> Result<bool> {
    let mut header = [0xff; 7];
    let mut payload = [0; 8191];
    loop {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        if reader.read_exact(&mut header[1..]).await.is_err()
            || header[0] != 0xff
            || header[1] & 0xf6 != 0xf0
            || (header[2] >> 2) & 0xf >= 13
        {
            return Ok(false);
        }
        let length = ((usize::from(header[3]) & 3) << 11)
            | (usize::from(header[4]) << 3)
            | (usize::from(header[5]) >> 5);
        let header_length = if header[1] & 1 == 0 { 9 } else { 7 };
        if length <= header_length || reader.read_exact(&mut payload[..length - 7]).await.is_err() {
            return Ok(false);
        }
        if reader
            .read(&mut header[..1])
            .await
            .map_err(|_| read_error())?
            == 0
        {
            return Ok(true);
        }
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
struct Program {
    number: u16,
    table_pid: u16,
    audio_pid: u16,
    clock_pid: u16,
    stream_type: u8,
}

#[derive(Default)]
struct Tables {
    pat: Option<(u16, u16)>,
    program: Option<Program>,
    audio_seen: bool,
}

async fn transport_stream(
    mut reader: BufReader<tokio::fs::File>,
    cancel: &CancellationToken,
) -> Result<Option<Program>> {
    let mut packet = [0x47; 188];
    let mut tables = Tables::default();
    loop {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        if reader.read_exact(&mut packet[1..]).await.is_err() || !tables.packet(&packet) {
            return Ok(None);
        }
        if reader
            .read(&mut packet[..1])
            .await
            .map_err(|_| read_error())?
            == 0
        {
            return Ok(tables.program.filter(|_| tables.audio_seen));
        }
    }
}

fn pid(pair: &[u8]) -> u16 {
    u16::from_be_bytes([pair[0], pair[1]]) & 0x1fff
}

fn section(payload: &[u8], id: u8) -> Option<&[u8]> {
    let start = usize::from(*payload.first()?) + 1;
    let body = payload.get(start..)?;
    if body.len() < 12 || body[0] != id || body[5] & 1 == 0 || body[6..8] != [0, 0] {
        return None;
    }
    let length = (usize::from(body[1] & 0xf) << 8) | usize::from(body[2]);
    let body = body.get(..length + 3)?;
    let crc = body.iter().fold(u32::MAX, |mut crc, byte| {
        crc ^= u32::from(*byte) << 24;
        for _ in 0..8 {
            crc = (crc << 1)
                ^ if crc & 0x8000_0000 != 0 {
                    0x04c1_1db7
                } else {
                    0
                };
        }
        crc
    });
    (crc == 0).then_some(body)
}

impl Tables {
    fn packet(&mut self, packet: &[u8; 188]) -> bool {
        if packet[0] != 0x47 || packet[1] & 0x80 != 0 || packet[3] & 0xc0 != 0 {
            return false;
        }
        let packet_pid = pid(&packet[1..3]);
        let starts = packet[1] & 0x40 != 0;
        let payload = match (packet[3] >> 4) & 3 {
            1 => &packet[4..],
            2 => &[],
            3 => match packet.get(5 + usize::from(packet[4])..) {
                Some(payload) => payload,
                None => return false,
            },
            _ => return false,
        };
        if packet_pid == 0x1fff || packet_pid == 0x11 {
            return true;
        }
        if packet_pid == 0 {
            let Some(pat) = section(payload, 0).filter(|pat| starts && pat.len() == 16) else {
                return false;
            };
            let entry = (u16::from_be_bytes([pat[8], pat[9]]), pid(&pat[10..12]));
            return entry.0 != 0 && entry.1 != 0 && consistent(&mut self.pat, entry);
        }
        let Some((number, table_pid)) = self.pat else {
            return false;
        };
        if packet_pid == table_pid {
            let Some(pmt) = section(payload, 2).filter(|pmt| starts && pmt.len() >= 21) else {
                return false;
            };
            let info_length = (usize::from(pmt[10] & 0xf) << 8) | usize::from(pmt[11]);
            let Some(stream) = pmt.get(12 + info_length..pmt.len() - 4) else {
                return false;
            };
            if stream.len() < 5
                || !matches!(stream[0], 0x03 | 0x04 | 0x0f)
                || u16::from_be_bytes([pmt[3], pmt[4]]) != number
            {
                return false;
            }
            let descriptors = (usize::from(stream[3] & 0xf) << 8) | usize::from(stream[4]);
            let audio_pid = pid(&stream[1..3]);
            let clock_pid = pid(&pmt[8..10]);
            return stream.len() == 5 + descriptors
                && audio_pid > 0x1f
                && audio_pid != table_pid
                && consistent(
                    &mut self.program,
                    Program {
                        number,
                        table_pid,
                        audio_pid,
                        clock_pid,
                        stream_type: stream[0],
                    },
                );
        }
        let Some(program) = self.program else {
            return false;
        };
        if packet_pid != program.audio_pid {
            return packet_pid == program.clock_pid && payload.is_empty();
        }
        if starts && !payload.is_empty() {
            if !matches!(payload, [0, 0, 1, 0xc0..=0xdf, ..]) {
                return false;
            }
            self.audio_seen = true;
        }
        true
    }
}

fn consistent<T: PartialEq>(slot: &mut Option<T>, value: T) -> bool {
    if let Some(previous) = slot {
        *previous == value
    } else {
        *slot = Some(value);
        true
    }
}
