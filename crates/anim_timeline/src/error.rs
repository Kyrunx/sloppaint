//! Shared error types for `anim_timeline` timeline manipulation, codecs, and exports.

use thiserror::Error;

/// Typed error enum for timeline mutations, binary codecs, and animation exports.
#[derive(Debug, Error)]
pub enum AnimError {
    /// Timeline contains zero tracks or zero frames.
    #[error("timeline has no frames to process")]
    EmptyTimeline,

    /// Requested frame index is outside `0..total_frames`.
    #[error("frame {frame} out of range (total frames: {total_frames})")]
    FrameOutOfRange { frame: u32, total_frames: u32 },

    /// Track ID did not match any track in the timeline.
    #[error("track {0} not found")]
    TrackNotFound(u64),

    /// Cel ID did not match any cel on the track.
    #[error("cel {0} not found")]
    CelNotFound(u64),

    /// Cel placement overlaps an existing cel on the same track.
    #[error("cel range [{start}, {end}) overlaps existing cel {existing_id}")]
    OverlappingCel {
        start: u32,
        end: u32,
        existing_id: u64,
    },

    /// Invalid configuration (e.g. non-positive FPS, out-of-bounds dims, missing font ref).
    #[error("invalid timeline or export configuration: {0}")]
    InvalidConfig(&'static str),

    /// Truncated, corrupted, or malformed binary codec payload.
    #[error("corrupt {section}: {reason}")]
    CorruptData {
        section: &'static str,
        reason: &'static str,
    },

    /// Numeric overflow computing buffer, offset, or atlas layout dimensions.
    #[error("numeric overflow: {0}")]
    Overflow(&'static str),

    /// Filesystem read/write error during project persistence or animation export.
    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// PNG encoding failure.
    #[error("PNG encoding error: {0}")]
    PngEncode(String),

    /// Aseprite binary import error.
    #[error("Aseprite import error: {0}")]
    AsepriteParse(String),
}
