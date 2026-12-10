//! Core frame-by-frame timeline model: tracks, cel exposures/holds, frame tags,
//! audio cue markers, playback transport (`Loop`, `PingPong`, `Once`), and
//! layer-visibility syncing with [`layer_psd::Document`].

use layer_psd::{Document, LayerId};
use thiserror::Error;

use crate::onion_skin::OnionSkinConfig;

/// Typed error enum for timeline mutations and animation rendering/export.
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

    /// Invalid configuration (e.g. non-positive FPS, zero sheet dimensions).
    #[error("invalid timeline or export configuration: {0}")]
    InvalidConfig(&'static str),

    /// Numeric overflow computing buffer or atlas layout dimensions.
    #[error("numeric overflow: {0}")]
    Overflow(&'static str),

    /// Filesystem write error during PNG sequence or sprite sheet export.
    #[error("I/O error writing animation export: {0}")]
    Io(#[from] std::io::Error),

    /// PNG encoding failure.
    #[error("PNG encoding error: {0}")]
    PngEncode(String),

    /// Aseprite binary import error.
    #[error("Aseprite import error: {0}")]
    AsepriteParse(String),
}

/// Looping behavior for real-time timeline playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackLoopMode {
    /// Wrap back to start after reaching the end frame.
    #[default]
    Loop,
    /// Reverse direction cleanly at both range endpoints.
    PingPong,
    /// Stop automatically at the end frame.
    Once,
}

/// Single keyframe/cel entry placed on an [`AnimTrack`], supporting multi-frame holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimCel {
    /// Unique identifier for this cel inside the timeline.
    pub id: u64,
    /// Zero-based first frame where this cel becomes active.
    pub start_frame: u32,
    /// Exposure hold duration in frames (`>= 1`).
    pub duration: u32,
    /// Referenced artwork layer inside [`layer_psd::Document`] (`None` = blank frame).
    pub layer_id: Option<LayerId>,
    /// Optional human-readable cel note or keyframe label (e.g. `"Breakdown"`).
    pub label: Option<String>,
}

impl AnimCel {
    /// Exclusive end frame index (`start_frame + duration`).
    #[must_use]
    pub const fn end_frame(&self) -> u32 {
        let dur = if self.duration == 0 { 1 } else { self.duration };
        self.start_frame.saturating_add(dur)
    }

    /// Returns `true` when `frame` falls within `[start_frame, end_frame())`.
    #[must_use]
    pub const fn covers_frame(&self, frame: u32) -> bool {
        frame >= self.start_frame && frame < self.end_frame()
    }
}

/// Horizontal animation track stacking cels in paint order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimTrack {
    /// Unique track ID.
    pub id: u64,
    /// Display name (e.g. `"Rough"`, `"Ink"`, `"Color"`).
    pub name: String,
    /// Whether this track contributes to final frame compositing.
    pub visible: bool,
    /// Locks editing on this track in UI hosts.
    pub locked: bool,
    /// Ordered sequence of non-overlapping cels on this track.
    pub cels: Vec<AnimCel>,
}

impl AnimTrack {
    /// Creates an empty visible track.
    #[must_use]
    pub fn new(id: u64, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            visible: true,
            locked: false,
            cels: Vec::new(),
        }
    }

    /// Returns the cel active at `frame`, if any.
    #[must_use]
    pub fn cel_at(&self, frame: u32) -> Option<&AnimCel> {
        self.cels.iter().find(|c| c.covers_frame(frame))
    }

    /// Returns the keyframe cel starting at exact `frame`, if one begins there.
    #[must_use]
    pub fn keyframe_starting_at(&self, frame: u32) -> Option<&AnimCel> {
        self.cels.iter().find(|c| c.start_frame == frame)
    }

    /// Inserts `cel` in chronological order, rejecting overlaps with existing cels.
    pub fn insert_cel(&mut self, mut cel: AnimCel) -> Result<(), AnimError> {
        cel.duration = cel.duration.max(1);
        let new_start = cel.start_frame;
        let new_end = cel.end_frame();
        if let Some(conflict) = self
            .cels
            .iter()
            .find(|c| new_start < c.end_frame() && new_end > c.start_frame)
        {
            return Err(AnimError::OverlappingCel {
                start: new_start,
                end: new_end,
                existing_id: conflict.id,
            });
        }
        self.cels.push(cel);
        self.cels.sort_by_key(|c| c.start_frame);
        Ok(())
    }

    /// Removes a cel by `cel_id`, returning it if found.
    pub fn remove_cel(&mut self, cel_id: u64) -> Result<AnimCel, AnimError> {
        let idx = self
            .cels
            .iter()
            .position(|c| c.id == cel_id)
            .ok_or(AnimError::CelNotFound(cel_id))?;
        Ok(self.cels.remove(idx))
    }

    /// Sets a cel's hold duration (`>= 1`), ensuring it does not overlap the next cel.
    pub fn set_cel_duration(&mut self, cel_id: u64, new_duration: u32) -> Result<(), AnimError> {
        if new_duration == 0 {
            return Err(AnimError::InvalidConfig("cel duration must be at least 1"));
        }
        let idx = self
            .cels
            .iter()
            .position(|c| c.id == cel_id)
            .ok_or(AnimError::CelNotFound(cel_id))?;
        let new_end = self.cels[idx].start_frame.saturating_add(new_duration);
        if let Some(next) = self.cels.get(idx + 1)
            && new_end > next.start_frame
        {
            return Err(AnimError::OverlappingCel {
                start: self.cels[idx].start_frame,
                end: new_end,
                existing_id: next.id,
            });
        }
        self.cels[idx].duration = new_duration;
        Ok(())
    }
}

/// Named loop section or clip tag spanning `[start_frame, end_frame]` inclusive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameTag {
    pub name: String,
    pub start_frame: u32,
    pub end_frame: u32,
    pub color: [u8; 4],
}

/// Optional timeline cue marker for syncing lip-sync, sound hits, or beats.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioCueMarker {
    pub frame: u32,
    pub label: String,
    pub offset_sec: f32,
}

/// Real-time playback transport state.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackState {
    pub playing: bool,
    pub current_frame: u32,
    pub accumulator_sec: f32,
    pub loop_mode: PlaybackLoopMode,
    /// Inclusive optional sub-range `[start, end]` for section loop playback.
    pub play_range: Option<(u32, u32)>,
    direction_forward: bool,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            playing: false,
            current_frame: 0,
            accumulator_sec: 0.0,
            loop_mode: PlaybackLoopMode::Loop,
            play_range: None,
            direction_forward: true,
        }
    }
}

impl PlaybackState {
    /// Starts playback cleanly from current frame.
    pub fn play(&mut self) {
        self.playing = true;
    }

    /// Pauses playback while preserving current playhead frame.
    pub fn pause(&mut self) {
        self.playing = false;
        self.accumulator_sec = 0.0;
    }

    /// Stops playback and rewinds to start of active range (or frame `0`).
    pub fn stop(&mut self) {
        self.playing = false;
        self.accumulator_sec = 0.0;
        self.direction_forward = true;
        self.current_frame = self.play_range.map_or(0, |(s, _)| s);
    }

    /// Advances playback by `dt_sec` seconds and returns `true` if `current_frame` changed.
    pub fn advance(&mut self, dt_sec: f32, fps: f32, total_frames: u32) -> bool {
        if !self.playing || total_frames == 0 || fps <= 0.0 || dt_sec <= 0.0 {
            return false;
        }
        let max_frame = total_frames - 1;
        let (range_start, range_end) = match self.play_range {
            Some((s, e)) => (s.min(max_frame), e.min(max_frame).max(s.min(max_frame))),
            None => (0, max_frame),
        };
        if range_start == range_end {
            let changed = self.current_frame != range_start;
            self.current_frame = range_start;
            return changed;
        }

        let frame_dur = 1.0 / fps;
        self.accumulator_sec += dt_sec;
        let mut moved = false;

        while self.accumulator_sec >= frame_dur {
            self.accumulator_sec -= frame_dur;
            moved = true;
            match self.loop_mode {
                PlaybackLoopMode::Loop => {
                    if self.current_frame >= range_end || self.current_frame < range_start {
                        self.current_frame = range_start;
                    } else {
                        self.current_frame += 1;
                    }
                }
                PlaybackLoopMode::PingPong => {
                    if self.current_frame < range_start {
                        self.current_frame = range_start;
                        self.direction_forward = true;
                    } else if self.current_frame > range_end {
                        self.current_frame = range_end;
                        self.direction_forward = false;
                    } else if self.direction_forward {
                        if self.current_frame >= range_end {
                            self.direction_forward = false;
                            self.current_frame = self.current_frame.saturating_sub(1);
                        } else {
                            self.current_frame += 1;
                        }
                    } else if self.current_frame <= range_start {
                        self.direction_forward = true;
                        self.current_frame += 1;
                    } else {
                        self.current_frame -= 1;
                    }
                }
                PlaybackLoopMode::Once => {
                    if self.current_frame >= range_end {
                        self.current_frame = range_end;
                        self.playing = false;
                        self.accumulator_sec = 0.0;
                        break;
                    } else if self.current_frame < range_start {
                        self.current_frame = range_start;
                    } else {
                        self.current_frame += 1;
                    }
                }
            }
        }

        moved
    }
}

/// Complete animation timeline tying cel tracks to [`layer_psd::Document`] layers.
#[derive(Debug, Clone)]
pub struct Timeline {
    /// Frames per second (default `24.0`).
    pub fps: f32,
    /// Total frame length of the sequence (always `>= 1`).
    pub total_frames: u32,
    /// Track list ordered bottom-to-top (matches compositing order).
    pub tracks: Vec<AnimTrack>,
    /// Named animation range tags (e.g. `"Idle"`, `"Walk"`).
    pub tags: Vec<FrameTag>,
    /// Audio/action cue markers.
    pub cues: Vec<AudioCueMarker>,
    /// Real-time playback transport state.
    pub playback: PlaybackState,
    /// Onion-skin visualization configuration.
    pub onion_skin: OnionSkinConfig,
    next_track_id: u64,
    next_cel_id: u64,
}

impl Timeline {
    /// Creates a timeline with `total_frames` (`>= 1`), `fps`, and one empty `"Track 1"`.
    pub fn new(total_frames: u32, fps: f32) -> Result<Self, AnimError> {
        if total_frames == 0 {
            return Err(AnimError::InvalidConfig("total_frames must be >= 1"));
        }
        if !fps.is_finite() || fps <= 0.0 {
            return Err(AnimError::InvalidConfig("fps must be finite and > 0"));
        }
        Ok(Self {
            fps,
            total_frames,
            tracks: vec![AnimTrack::new(1, "Track 1")],
            tags: Vec::new(),
            cues: Vec::new(),
            playback: PlaybackState::default(),
            onion_skin: OnionSkinConfig::default(),
            next_track_id: 2,
            next_cel_id: 1,
        })
    }

    /// Creates a new track and returns its ID.
    pub fn add_track(&mut self, name: impl Into<String>) -> u64 {
        let id = self.next_track_id;
        self.next_track_id += 1;
        self.tracks.push(AnimTrack::new(id, name));
        id
    }

    /// Places a new cel on `track_id` referencing optional `layer_id` and returns its cel ID.
    pub fn add_cel(
        &mut self,
        track_id: u64,
        start_frame: u32,
        duration: u32,
        layer_id: Option<LayerId>,
    ) -> Result<u64, AnimError> {
        if start_frame >= self.total_frames {
            return Err(AnimError::FrameOutOfRange {
                frame: start_frame,
                total_frames: self.total_frames,
            });
        }
        let dur = duration.max(1);
        let cel_id = self.next_cel_id;
        self.next_cel_id += 1;
        let cel = AnimCel {
            id: cel_id,
            start_frame,
            duration: dur,
            layer_id,
            label: None,
        };
        let end = cel.end_frame();
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or(AnimError::TrackNotFound(track_id))?;
        track.insert_cel(cel)?;
        if end > self.total_frames {
            self.total_frames = end;
        }
        Ok(cel_id)
    }

    /// Deletes `frame` across all tracks, shrinking holds or shifting subsequent frames left.
    pub fn delete_frame(&mut self, frame: u32) -> Result<(), AnimError> {
        if frame >= self.total_frames {
            return Err(AnimError::FrameOutOfRange {
                frame,
                total_frames: self.total_frames,
            });
        }
        if self.total_frames <= 1 {
            return Err(AnimError::InvalidConfig(
                "cannot delete the only remaining frame",
            ));
        }

        for track in &mut self.tracks {
            let mut next_cels = Vec::with_capacity(track.cels.len());
            for mut cel in track.cels.drain(..) {
                if frame >= cel.start_frame && frame < cel.end_frame() {
                    if cel.duration > 1 {
                        cel.duration -= 1;
                        next_cels.push(cel);
                    }
                } else if cel.start_frame > frame {
                    cel.start_frame -= 1;
                    next_cels.push(cel);
                } else {
                    next_cels.push(cel);
                }
            }
            track.cels = next_cels;
        }

        self.tags.retain_mut(|tag| {
            if frame >= tag.start_frame && frame <= tag.end_frame {
                if tag.end_frame == tag.start_frame {
                    return false;
                }
                tag.end_frame -= 1;
            } else if tag.start_frame > frame {
                tag.start_frame -= 1;
                tag.end_frame -= 1;
            }
            true
        });
        self.cues.retain_mut(|cue| {
            if cue.frame == frame {
                false
            } else {
                if cue.frame > frame {
                    cue.frame -= 1;
                }
                true
            }
        });

        self.total_frames -= 1;
        let max_f = self.total_frames - 1;
        self.playback.current_frame = self.playback.current_frame.min(max_f);
        if let Some((s, e)) = self.playback.play_range {
            self.playback.play_range = Some((s.min(max_f), e.min(max_f)));
        }
        Ok(())
    }

    /// Adds a named frame tag, validating bounds against `total_frames`.
    pub fn add_tag(&mut self, tag: FrameTag) -> Result<(), AnimError> {
        if tag.start_frame >= self.total_frames || tag.end_frame >= self.total_frames {
            return Err(AnimError::FrameOutOfRange {
                frame: tag.end_frame.max(tag.start_frame),
                total_frames: self.total_frames,
            });
        }
        if tag.end_frame < tag.start_frame {
            return Err(AnimError::InvalidConfig(
                "tag end_frame must be >= start_frame",
            ));
        }
        self.tags.push(tag);
        Ok(())
    }

    /// Adds an audio/timing cue marker at `frame`.
    pub fn add_cue(
        &mut self,
        frame: u32,
        label: impl Into<String>,
        offset_sec: f32,
    ) -> Result<(), AnimError> {
        if frame >= self.total_frames {
            return Err(AnimError::FrameOutOfRange {
                frame,
                total_frames: self.total_frames,
            });
        }
        self.cues.push(AudioCueMarker {
            frame,
            label: label.into(),
            offset_sec,
        });
        Ok(())
    }

    /// Collects active visible cel [`LayerId`]s at `frame` in bottom-to-top track order.
    #[must_use]
    pub fn active_layer_ids_at(&self, frame: u32) -> Vec<LayerId> {
        let mut ids = Vec::new();
        for track in &self.tracks {
            if !track.visible {
                continue;
            }
            if let Some(cel) = track.cel_at(frame)
                && let Some(layer_id) = cel.layer_id
            {
                ids.push(layer_id);
            }
        }
        ids
    }

    /// Returns `true` if any visible track starts a new keyframe cel at exact `frame`.
    #[must_use]
    pub fn is_keyframe(&self, frame: u32) -> bool {
        self.tracks
            .iter()
            .filter(|t| t.visible)
            .any(|t| t.keyframe_starting_at(frame).is_some())
    }

    /// Advances playback by `dt_sec` and returns updated current frame if it moved.
    pub fn tick(&mut self, dt_sec: f32) -> Option<u32> {
        if self.playback.advance(dt_sec, self.fps, self.total_frames) {
            Some(self.playback.current_frame)
        } else {
            None
        }
    }

    /// Collects all layers referenced anywhere in any timeline cel.
    #[must_use]
    pub fn referenced_layer_ids(&self) -> Vec<LayerId> {
        let mut out = Vec::new();
        for track in &self.tracks {
            for cel in &track.cels {
                if let Some(id) = cel.layer_id
                    && !out.contains(&id)
                {
                    out.push(id);
                }
            }
        }
        out
    }

    /// Toggles layer visibility in `doc` so layers linked to timeline cels are visible ONLY
    /// when active at `frame` (unreferenced static/background layers remain untouched).
    pub fn sync_document_visibility(&self, doc: &mut Document, frame: u32) {
        let all_cel_layers = self.referenced_layer_ids();
        let active = self.active_layer_ids_at(frame);
        for id in all_cel_layers {
            if let Some(layer) = doc.find_layer_mut(id) {
                layer.visible = active.contains(&id);
            }
        }
    }
}
