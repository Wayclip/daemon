use std::fmt::Display;
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::common::gst::guard::CaptureHealth;
use crate::common::video::ring::RingBuffer;

const LOG_INTERVAL: Duration = Duration::from_secs(15);
const LOW_FLOW_STREAK: u32 = 2;

/// Spawn continous memory logging
pub fn spawn(ring: Arc<Mutex<RingBuffer>>, health: Arc<CaptureHealth>, target_fps: f64) {
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }

    tokio::spawn(run(ring, health, target_fps));
}

async fn run(ring: Arc<Mutex<RingBuffer>>, health: Arc<CaptureHealth>, target_fps: f64) {
    let started = Instant::now();
    let mut ticker = tokio::time::interval(LOG_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut counters = Counters::default();
    let mut low_streak = 0;

    loop {
        ticker.tick().await;

        let sample = Sample::capture(
            started,
            &ring,
            &mut counters,
            target_fps,
            health.total_dropped(),
        );
        log::debug!("{}", sample);

        if sample.video_flowing {
            low_streak = 0;
            continue;
        }

        low_streak += 1;
        if low_streak == LOW_FLOW_STREAK {
            log::warn!(
                "capture chain has been under target for 2 intervals: {:.2} fps, target {:.0}, ring holds {} frames, {} buffers dropped total",
                sample.video_fps,
                target_fps,
                sample.video_frames,
                sample.dropped,
            );
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct Heap {
    arena: u64,
    other_anon: u64,
}

impl Heap {
    fn read() -> Self {
        let Ok(smaps) = fs::read_to_string("/proc/self/smaps") else {
            return Self::default();
        };

        let mut out = Self::default();
        let mut region: Option<&str> = None;
        let mut anonymous = 0;

        for line in smaps.lines() {
            if is_mapping_header(line) {
                flush_region(&mut out, region, anonymous);
                region = line.split_whitespace().last();
                anonymous = 0;
            } else if let Some(rest) = line.strip_prefix("Anonymous:") {
                anonymous = parse_first_u64(rest) * 1000;
            }
        }
        flush_region(&mut out, region, anonymous);

        out
    }
}

fn flush_region(heap: &mut Heap, region: Option<&str>, anonymous: u64) {
    if anonymous == 0 {
        return;
    }
    if region == Some("[anon:mimalloc]") {
        heap.arena += anonymous;
    } else {
        heap.other_anon += anonymous;
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct Residency {
    rss: u64,
    rss_anon: u64,
    rss_file: u64,
    rss_shmem: u64,
    private_dirty: u64,
    anom_huge_pages: u64,
}

impl Residency {
    fn read() -> Self {
        let rollup = fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
        let status = fs::read_to_string("/proc/self/status").unwrap_or_default();

        Self {
            rss: proc_value_kb(&rollup, "Rss"),
            rss_anon: proc_value_kb(&status, "RssAnon"),
            rss_file: proc_value_kb(&status, "RssFile"),
            rss_shmem: proc_value_kb(&status, "RssShmem"),
            private_dirty: proc_value_kb(&rollup, "Private_Dirty"),
            anom_huge_pages: proc_value_kb(&rollup, "AnonHugePages"),
        }
    }
}

fn is_mapping_header(line: &str) -> bool {
    line.starts_with(|c: char| c.is_ascii_hexdigit()) && line.contains('-')
}

fn parse_first_u64(text: &str) -> u64 {
    text.split_whitespace()
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

fn proc_value_kb(text: &str, key: &str) -> u64 {
    text.lines()
        .find_map(|line| {
            let value = line.strip_prefix(key)?.strip_prefix(':')?;
            value.split_whitespace().next()?.parse::<u64>().ok()
        })
        .unwrap_or(0)
        * 1000
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    elapsed_secs: u64,
    residency: Residency,
    heap: Heap,
    video_frames: usize,
    audio_frames: usize,
    ring_bytes: usize,
    video_fps: f64,
    audio_fps: f64,
    dropped: u64,
    video_flowing: bool,
}

#[derive(Debug, Default, Clone, Copy)]
struct Counters {
    video: u64,
    audio: u64,
    at: Option<Instant>,
}

impl Sample {
    fn capture(
        started: Instant,
        ring: &Arc<Mutex<RingBuffer>>,
        counters: &mut Counters,
        target_fps: f64,
        dropped: u64,
    ) -> Self {
        let (video_frames, audio_frames, video_total, audio_total, ring_bytes) = {
            let ring = ring.lock();
            (
                ring.video_frames.len(),
                ring.audio_frames.len(),
                ring.video_frames_received,
                ring.audio_frames_received,
                ring.total_buffer_bytes,
            )
        };

        let now = Instant::now();
        let (video_fps, audio_fps) = match counters.at {
            Some(last) => {
                let secs = now.duration_since(last).as_secs_f64().max(0.001);
                (
                    video_total.saturating_sub(counters.video) as f64 / secs,
                    audio_total.saturating_sub(counters.audio) as f64 / secs,
                )
            }
            None => (0.0, 0.0),
        };
        *counters = Counters {
            video: video_total,
            audio: audio_total,
            at: Some(now),
        };

        Self {
            elapsed_secs: started.elapsed().as_secs(),
            residency: Residency::read(),
            heap: Heap::read(),
            video_frames,
            audio_frames,
            ring_bytes,
            video_fps,
            audio_fps,
            dropped,
            video_flowing: video_fps >= (target_fps - 2.0).max(1.0),
        }
    }
}

impl Display for Sample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let r = &self.residency;
        let h = &self.heap;
        write!(
            f,
            "t={:>6}s rss={:.0}M rss_anon={:.0}M rss_file={:.0}M rss_shmem={:.0}M dirty={:.0}M \
             mimalloc={:.0}M other_anon={:.0}M thp={:.0}M ring={:.1}M v={} a={} \
             vfps={:.2} afps={:.2} flow={} drop={}",
            self.elapsed_secs,
            mb(r.rss),
            mb(r.rss_anon),
            mb(r.rss_file),
            mb(r.rss_shmem),
            mb(r.private_dirty),
            mb(h.arena),
            mb(h.other_anon),
            mb(r.anom_huge_pages),
            self.ring_bytes as f64 / 1_000_000.0,
            self.video_frames,
            self.audio_frames,
            self.video_fps,
            self.audio_fps,
            if self.video_flowing { "yes" } else { "NO" },
            self.dropped,
        )
    }
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1_000_000.0
}
