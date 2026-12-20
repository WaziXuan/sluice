//! Resume checkpoint format. Versioned JSON; anything unreadable or unknown is
//! ignored so a damaged checkpoint starts the download from scratch.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::plan::Piece;

pub(crate) const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Segment {
    pub start: u64,
    pub end: u64,
    pub done: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Checkpoint {
    pub version: u32,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_modified: Option<String>,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub segments: Vec<Segment>,
}

impl Checkpoint {
    pub(crate) fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
    /// `None` for anything that is not a checkpoint of a known format version.
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        let checkpoint: Self = serde_json::from_value(value.clone()).ok()?;
        if checkpoint.version != FORMAT_VERSION {
            return None;
        }
        Some(checkpoint)
    }

    /// Converts segments into pieces, requiring them to tile `[0, total)` exactly.
    /// `None` when the shape is inconsistent.
    pub(crate) fn pieces(&self, total: u64) -> Option<Vec<Piece>> {
        if self.segments.is_empty() {
            return None;
        }
        let mut pos = 0u64;
        let mut pieces = Vec::with_capacity(self.segments.len());
        for seg in &self.segments {
            if seg.start != pos || seg.end <= seg.start || seg.end > total {
                return None;
            }
            if seg.done > seg.end - seg.start {
                return None;
            }
            let mut piece = Piece::fresh(seg.start, seg.end);
            piece.done = seg.done;
            piece.finished = seg.done == seg.end - seg.start;
            pos = seg.end;
            pieces.push(piece);
        }
        if pos != total {
            return None;
        }
        Some(pieces)
    }
}

#[cfg(test)]
impl Checkpoint {
    fn from_pieces(
        etag: Option<String>,
        last_modified: Option<String>,
        total: u64,
        pieces: &[Piece],
    ) -> Self {
        Self {
            version: FORMAT_VERSION,
            etag,
            last_modified,
            total: Some(total),
            segments: pieces
                .iter()
                .map(|p| Segment {
                    start: p.start,
                    end: p.end,
                    done: p.done,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trip() {
        let mut pieces = vec![Piece::fresh(0, 100), Piece::fresh(100, 250)];
        pieces[0].done = 40;
        pieces[0].finished = false;
        let checkpoint = Checkpoint::from_pieces(Some("v1".into()), None, 250, &pieces);
        let value = checkpoint.to_value();
        let parsed = Checkpoint::from_value(&value).expect("parses");
        assert_eq!(parsed, checkpoint);
        assert_eq!(parsed.version, FORMAT_VERSION);
        let restored = parsed.pieces(250).expect("pieces");
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].done, 40);
        assert_eq!(restored[1].done, 0);
    }

    #[test]
    fn unknown_or_damaged_checkpoints_are_ignored() {
        assert!(Checkpoint::from_value(&json!({"version": 99})).is_none());
        assert!(Checkpoint::from_value(&json!({"version": 1})).is_some());
        assert!(Checkpoint::from_value(&json!({"nonsense": true})).is_none());
        assert!(Checkpoint::from_value(&json!("just a string")).is_none());
        assert!(Checkpoint::from_value(&Value::Null).is_none());
    }

    #[test]
    fn bad_shapes_are_rejected() {
        let base = Checkpoint {
            version: 1,
            etag: None,
            last_modified: None,
            total: Some(100),
            segments: vec![Segment {
                start: 0,
                end: 100,
                done: 10,
            }],
        };
        assert!(base.pieces(100).is_some());

        // Gap between segments.
        let mut gap = base.clone();
        gap.segments = vec![
            Segment {
                start: 0,
                end: 40,
                done: 0,
            },
            Segment {
                start: 50,
                end: 100,
                done: 0,
            },
        ];
        assert!(gap.pieces(100).is_none());

        // Does not reach total.
        let mut short = base.clone();
        short.segments[0].end = 90;
        assert!(short.pieces(100).is_none());

        // done beyond the segment length.
        let mut over = base.clone();
        over.segments[0].done = 101;
        assert!(over.pieces(100).is_none());

        // Empty segments.
        let mut empty = base.clone();
        empty.segments.clear();
        assert!(empty.pieces(100).is_none());
    }
}
