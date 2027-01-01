use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use gstreamer::prelude::*;
use gstreamer::{
    self as gst, BufferFlags, Element, EventView, PadProbeData, PadProbeReturn, PadProbeType,
};
use gstreamer_video::{self as gst_video, VideoFormat, VideoInfoDmaDrm};
use parking_lot::Mutex;

// TODO: possibly move this up into the config?
const FAILED_AFTER_CONSECUTIVE_DROPS: u32 = 20;

/// Track the number of dropped frames in a row, as well as total. We will use this to know when to
/// fail the pipeline
#[derive(Default, Debug)]
pub struct CaptureHealth {
    consecutive_dropped: AtomicU32,
    total_dropped: AtomicU64,
}

impl CaptureHealth {
    /// Check if the consecutive frame drop is above the set threshold.
    pub fn has_failed(&self) -> bool {
        self.consecutive_dropped.load(Ordering::Relaxed) >= FAILED_AFTER_CONSECUTIVE_DROPS
    }

    /// Get the total dropped frames
    /// TODO: WHY?
    pub fn total_dropped(&self) -> u64 {
        self.total_dropped.load(Ordering::Relaxed)
    }

    /// Reset the consecutive count to 0
    pub fn reset(&self) {
        self.consecutive_dropped.store(0, Ordering::Relaxed);
    }

    /// We return this when we encounter a healthy frame
    fn good(&self) -> PadProbeReturn {
        if self.consecutive_dropped.load(Ordering::Relaxed) != 0 {
            self.consecutive_dropped.store(0, Ordering::Relaxed);
        }
        PadProbeReturn::Ok
    }
    /// We return this when we encounter a bad frame

    fn bad(&self) -> PadProbeReturn {
        self.consecutive_dropped.fetch_add(1, Ordering::Relaxed);
        self.total_dropped.fetch_add(1, Ordering::Relaxed);
        PadProbeReturn::Drop
    }
}

/// We will be checking any incoming frame against this format
#[derive(Clone, Copy, Default)]
struct ExpectedFrame {
    format: Option<VideoFormat>,
    width: u32,
    height: u32,
    // keep as bool, comparisons are easier down the line
    dmabuf: bool,
}

/// Basically, this is to find faulty frames and drop them instead of causing a fatal error.
pub struct VideoBufferGuard;

impl VideoBufferGuard {
    pub fn attach(element: &Element, health: Arc<CaptureHealth>) {
        // only video sources
        let Some(pad) = element.static_pad("sink") else {
            return;
        };

        let expected: Arc<Mutex<ExpectedFrame>> = Arc::new(Mutex::new(ExpectedFrame::default()));
        pad.add_probe(
            PadProbeType::BUFFER | PadProbeType::EVENT_DOWNSTREAM,
            move |_, info| match &info.data {
                Some(PadProbeData::Event(event)) => {
                    if let EventView::Caps(c) = event.view() {
                        *expected.lock() = Self::expected_from(c.caps());
                    }
                    PadProbeReturn::Ok
                }
                Some(PadProbeData::Buffer(buffer)) => {
                    let want = *expected.lock();
                    let n_mem = buffer.n_memory();
                    let meta = buffer.meta::<gst_video::VideoMeta>();

                    let corrupt = buffer.flags().contains(BufferFlags::CORRUPTED) || n_mem == 0;
                    let not_dmabuf =
                        want.dmabuf && n_mem > 0 && !buffer.peek_memory(0).is_type("dmabuf");

                    let mut mismatch = false;
                    let mut too_many_mem = false;
                    if let Some(meta) = meta.as_ref() {
                        mismatch = want.format.is_some_and(|f| {
                            meta.format() != f && meta.format() != VideoFormat::DmaDrm
                        }) || (want.width != 0 && meta.width() < want.width)
                            || (want.height != 0 && meta.height() < want.height);
                        too_many_mem = (n_mem as u32) > meta.n_planes();
                    }

                    if corrupt || not_dmabuf || mismatch || too_many_mem {
                        health.bad()
                    } else {
                        health.good()
                    }
                }
                _ => PadProbeReturn::Ok,
            },
        );
    }

    fn expected_from(caps: &gst::CapsRef) -> ExpectedFrame {
        let dmabuf = caps
            .features(0)
            .is_some_and(|f| f.contains("memory:DMABuf"));
        let (width, height) = caps
            .structure(0)
            .map(|s| {
                (
                    s.get::<i32>("width").unwrap_or(0).max(0) as u32,
                    s.get::<i32>("height").unwrap_or(0).max(0) as u32,
                )
            })
            .unwrap_or((0, 0));

        ExpectedFrame {
            format: Self::format_of(caps),
            width,
            height,
            dmabuf,
        }
    }

    fn format_of(caps: &gst::CapsRef) -> Option<VideoFormat> {
        if caps
            .structure(0)?
            .get::<&str>("format")
            .is_ok_and(|f| f == "DMA_DRM")
        {
            VideoInfoDmaDrm::from_caps(caps)
                .ok()?
                .to_video_info()
                .ok()
                .map(|i| i.format())
        } else {
            gst_video::VideoInfo::from_caps(caps)
                .ok()
                .map(|i| i.format())
        }
    }
}
