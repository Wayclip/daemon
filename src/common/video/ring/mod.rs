use std::collections::VecDeque;
use std::time::Instant;

use gstreamer::ClockTime;
use wayclip_core::models::error::WayclipError;

use crate::common::video::ring::data::{EncodedFrame, SaveData};

pub mod data;

const DEFAULT_BACKWARDS_THRESHOLD_SECONDS: u64 = 1;

/// This object is the ring buffer. It will actually hold all the frames in the memory, along with
/// caps, pts and start times to make sure everything is in sync. New frames are pushed into a
/// VecDeque, which pops the back once length exceeds maximum capacity
#[derive(Debug)]
pub struct RingBuffer {
    // The frames for video & audio
    pub video_frames: VecDeque<EncodedFrame>,
    pub audio_frames: VecDeque<EncodedFrame>,
    // Capabilities (caps) of the video/audio stream so we can re-encode properly
    pub video_caps: Option<gstreamer::Caps>,
    pub audio_caps: Option<gstreamer::Caps>,
    // The first PTS
    pub video_first_pts: Option<ClockTime>,
    pub audio_first_pts: Option<ClockTime>,
    // Start timestamp
    pub video_start_instant: Option<Instant>,
    pub audio_start_instant: Option<Instant>,
    // Timestamp of most recent frame (we need this to detect stalls inside pipeline without
    // watchdog)
    pub video_last_instant: Option<Instant>,
    pub audio_last_instant: Option<Instant>,
    // The offset for PTS
    pub video_pts_offset_ns: i64,
    pub audio_pts_offset_ns: i64,
    // Flag to synchronise video/audio
    pub awaiting_video_resync: bool,
    pub awaiting_audio_resync: bool,
    // Pts to synchronise to
    pub video_resync_reference: Option<ClockTime>,
    pub audio_resync_reference: Option<ClockTime>,
    // Maximum duration fo the ring buffer, after which frames will be popped
    pub max_duration: ClockTime,

    // Tracking variables for debug statistics
    pub video_frames_received: u64,
    pub audio_frames_received: u64,
    pub total_buffer_bytes: usize,
}

impl RingBuffer {
    pub fn new(max_duration: ClockTime) -> Self {
        Self {
            video_frames: VecDeque::new(),
            audio_frames: VecDeque::new(),
            video_caps: None,
            audio_caps: None,
            video_first_pts: None,
            audio_first_pts: None,
            video_start_instant: None,
            audio_start_instant: None,
            video_last_instant: None,
            audio_last_instant: None,
            max_duration,
            video_pts_offset_ns: 0,
            audio_pts_offset_ns: 0,
            awaiting_video_resync: false,
            awaiting_audio_resync: false,
            video_resync_reference: None,
            audio_resync_reference: None,
            video_frames_received: 0,
            audio_frames_received: 0,
            total_buffer_bytes: 0,
        }
    }

    /// Method allowing us to push a new video frame
    pub fn push_video_frame(&mut self, frame: EncodedFrame) -> Result<(), WayclipError> {
        // If the frame recieved is the first one (since we didnt have first PTS stored), uupdate
        // the timestamp
        if self.video_first_pts.is_none() {
            self.video_first_pts = Some(frame.pts);
            self.video_start_instant = Some(Instant::now());
        }

        self.video_last_instant = Some(Instant::now());

        // Increment debug counters
        self.video_frames_received += 1;
        self.total_buffer_bytes += frame.payload.size();

        // Now, we can call the method to push into VecDeque & then evict_old_frames which checks
        // every frame using timestamps
        self.video_frames.push_back(frame);
        self.evict_old_frames()
    }

    // Same method as for audio, but instead we are handing auido frames. Both call same
    // evict_old_frames method
    pub fn push_audio_frame(&mut self, frame: EncodedFrame) -> Result<(), WayclipError> {
        if self.audio_first_pts.is_none() {
            self.audio_first_pts = Some(frame.pts);
            self.audio_start_instant = Some(Instant::now());
        }

        self.audio_last_instant = Some(Instant::now());

        self.audio_frames_received += 1;
        self.total_buffer_bytes += frame.payload.size();
        self.audio_frames.push_back(frame);
        self.evict_old_frames()
    }

    // Re-Sync works by grabbing onto the last known frame and recording its PTS. This PTS is then
    // used to compare the new start pos and we can adjust correctly
    pub fn begin_resync(&mut self) {
        let v = self.video_frames.back().map(|f| f.pts);
        let a = self.audio_frames.back().map(|f| f.pts);
        let common = match (v, a) {
            (Some(v), Some(a)) => Some(v.max(a)),
            (v, a) => v.or(a),
        };
        self.video_resync_reference = common;
        self.audio_resync_reference = common;
        self.awaiting_video_resync = true;
        self.awaiting_audio_resync = true;

        log::debug!(
            "resync added references, video_ref: {:?} audio_ref: {:?}",
            self.video_resync_reference,
            self.audio_resync_reference
        );
    }

    // Quick little method to just gra the front most frame and extract its PTS
    fn get_pts(&self) -> Result<(ClockTime, ClockTime), WayclipError> {
        Ok((
            self.video_frames
                .front()
                .ok_or_else(|| WayclipError::Fatal("No front video frame".into()))?
                .pts,
            self.video_frames
                .back()
                .ok_or_else(|| WayclipError::Fatal("No back video frame".into()))?
                .pts,
        ))
    }

    // Evict old frames uses timestamps to remove old/expired frames
    pub fn evict_old_frames(&mut self) -> Result<(), WayclipError> {
        // We keep looping whilst we have frames, or until an internal condition breaks the loop
        while self.video_frames.len() > 1 {
            // Extract front-most PTS
            let (front_pts, back_pts) = self.get_pts()?;

            // Non-monotonic clock jump detection
            if front_pts > back_pts {
                let jump = front_pts.saturating_sub(back_pts);
                // If the jump is too big, we destroy ourselves, reset all data, and push this frame
                // as a new one. Quite harsh, but overwise we can have large jumps in video
                if jump > ClockTime::from_seconds(DEFAULT_BACKWARDS_THRESHOLD_SECONDS) {
                    log::warn!(
                        "True PTS clock reset detected (jumped back {}ms) — clearing ring buffer",
                        jump.mseconds()
                    );
                    let latest = self.video_frames.pop_back().unwrap();
                    self.reset();
                    self.total_buffer_bytes = latest.payload.size();
                    self.video_frames.push_back(latest);
                    return Ok(());
                }

                // Even if not a large jump, we will pop the back, get its size and remove it from
                // total for debug info
                if let Some(popped) = self.video_frames.pop_back() {
                    self.total_buffer_bytes = self
                        .total_buffer_bytes
                        .saturating_sub(popped.payload.size());
                }

                // Since jump happened, we will exit loop here
                break;
            }

            // Now, our difference between back and fron PTS is below the maximum duration, we will
            // also exit
            if back_pts.saturating_sub(front_pts) < self.max_duration {
                break;
            }

            // Then, since we are over the time limit, we pop the front, and subtract the size from
            // our counter
            if let Some(popped) = self.video_frames.pop_front() {
                self.total_buffer_bytes = self
                    .total_buffer_bytes
                    .saturating_sub(popped.payload.size());
            }

            // Prune audio lagging behind the oldest video frame
            if let Some(oldest_video) = self.video_frames.front() {
                let threshold = oldest_video
                    .pts
                    .saturating_sub(ClockTime::from_mseconds(100));
                if self.audio_frames.back().is_some_and(|a| {
                    a.pts.saturating_add(ClockTime::from_seconds(5)) < oldest_video.pts
                }) {
                    static WARNED: std::sync::atomic::AtomicBool =
                        std::sync::atomic::AtomicBool::new(false);
                    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        log::warn!(
                            "audio and video PTS are on different timelines (gap > 5s). not pruning audio"
                        );
                    }
                    break;
                }
                while self.audio_frames.front().is_some_and(|a| a.pts < threshold) {
                    if let Some(p) = self.audio_frames.pop_front() {
                        self.total_buffer_bytes =
                            self.total_buffer_bytes.saturating_sub(p.payload.size());
                    }
                }
            }
        }

        // Keep audio duration within bounds
        if let Some(newest) = self.audio_frames.back() {
            let newest_pts = newest.pts;
            while self.audio_frames.len() > 1
                && newest_pts.saturating_sub(self.audio_frames.front().unwrap().pts)
                    >= self.max_duration
            {
                if let Some(popped) = self.audio_frames.pop_front() {
                    self.total_buffer_bytes = self
                        .total_buffer_bytes
                        .saturating_sub(popped.payload.size());
                }
            }
        }

        Ok(())
    }

    // Get snapshot allows us to extract data without bringing down the whole buffer, meaning we
    // keep it rolling.
    pub fn get_snapshot(&self) -> Result<SaveData, WayclipError> {
        // Video caps needed for re-encoding
        let video_caps = self.video_caps.clone().ok_or_else(|| {
            WayclipError::Error("No video caps - pipeline may not have started yet".into())
        })?;

        if self.video_frames.is_empty() {
            return Err(WayclipError::Error(
                "Ring buffer is empty - nothing to save".into(),
            ));
        }

        let first_pts = self.video_first_pts.unwrap_or(ClockTime::ZERO);

        log::debug!(
            "Ring buffer before drain: {} video frames, {} audio frames",
            self.video_frames.len(),
            self.audio_frames.len()
        );

        // We have to get data past the first keyframe, otherwise it will get corrupted. So find
        // first keyframe, remove everthing before that
        let keyframe_idx = self
            .video_frames
            .iter()
            .position(|f| f.is_keyframe)
            .ok_or_else(|| {
                WayclipError::Error("No keyframe in buffer yet, try again in a moment".into())
            })?;

        if keyframe_idx > 0 {
            log::debug!("Skipping {} frames before first keyframe", keyframe_idx);
        }

        let video_frames: Vec<EncodedFrame> = self
            .video_frames
            .iter()
            .skip(keyframe_idx)
            .cloned()
            .collect();

        // Acquire the true start and end PTS
        let video_start_pts = video_frames
            .first()
            .map(|f| f.pts)
            .unwrap_or(ClockTime::ZERO)
            .saturating_sub(first_pts);
        let video_end_pts = video_frames
            .last()
            .map(|f| f.pts)
            .unwrap_or(ClockTime::ZERO)
            .saturating_sub(first_pts);
        let duration = video_end_pts.saturating_sub(video_start_pts);

        log::debug!(
            "Video timestamp range: {}ms to {}ms (span: {}ms)",
            video_start_pts.mseconds(),
            video_end_pts.mseconds(),
            duration.mseconds()
        );

        let video_start = video_frames
            .first()
            .map(|f| f.pts)
            .unwrap_or(ClockTime::ZERO);
        let video_last = video_frames.last();
        let video_end = video_last.map(|f| f.pts).unwrap_or(ClockTime::ZERO);
        let duration = video_end.saturating_sub(video_start);

        let tail = video_last
            .and_then(|f| f.duration)
            .unwrap_or(ClockTime::from_mseconds(34));
        let video_stop = video_end.saturating_add(tail);

        let mut audio_start_idx = self
            .audio_frames
            .iter()
            .rposition(|a| a.pts <= video_start)
            .unwrap_or(0);
        if let Some(a) = self.audio_frames.get(audio_start_idx) {
            let a_end = a.pts.saturating_add(a.duration.unwrap_or(ClockTime::ZERO));
            if a.pts < video_start && a_end <= video_start {
                audio_start_idx += 1;
            }
        }
        let audio_frames: Vec<EncodedFrame> = self
            .audio_frames
            .iter()
            .skip(audio_start_idx)
            .take_while(|a| a.pts < video_stop)
            .cloned()
            .collect();

        log::debug!(
            "Draining {} video frames, {} audio frames, duration of {}s",
            video_frames.len(),
            audio_frames.len(),
            duration.seconds(),
        );

        Ok(SaveData {
            video_frames,
            audio_frames,
            video_caps,
            audio_caps: self.audio_caps.clone(),
            duration,
        })
    }

    pub fn flush_frames(&mut self) {
        self.video_frames.clear();
        self.audio_frames.clear();
        self.video_first_pts = None;
        self.audio_first_pts = None;
        self.video_start_instant = None;
        self.audio_start_instant = None;
        self.video_pts_offset_ns = 0;
        self.audio_pts_offset_ns = 0;
        self.awaiting_video_resync = false;
        self.awaiting_audio_resync = false;
        self.video_resync_reference = None;
        self.audio_resync_reference = None;
        self.total_buffer_bytes = 0;
    }

    fn reset(&mut self) {
        self.video_frames.clear();
        self.audio_frames.clear();
        self.video_first_pts = None;
        self.audio_first_pts = None;
        self.video_start_instant = None;
        self.audio_start_instant = None;
        self.video_pts_offset_ns = 0;
        self.audio_pts_offset_ns = 0;
        self.awaiting_video_resync = false;
        self.awaiting_audio_resync = false;
        self.video_resync_reference = None;
        self.audio_resync_reference = None;
        self.video_frames_received = 0;
        self.audio_frames_received = 0;
        self.total_buffer_bytes = 0;
    }
}
