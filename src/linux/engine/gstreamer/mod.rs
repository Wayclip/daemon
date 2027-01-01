use std::sync::Arc;
use std::time::Instant;

use gstreamer::glib::object::Cast;
use gstreamer::{ClockTime, Element, State};
use gstreamer_app::AppSinkCallbacks;
use parking_lot::Mutex;
use wayclip_core::models::daemon::pipewire::PipewireManager;
use wayclip_core::models::error::WayclipError;
use wayclip_core::settings::UserSettings;
use wayclip_core::settings::recording::{CaptureMode, CodecType};

use crate::common::gst::app::GStreamerApp;
use crate::common::gst::guard::CaptureHealth;
use crate::common::gst::pipeline::GStreamerPipeline;
use crate::common::video::ring::RingBuffer;
use crate::common::video::ring::data::{ContentType, EncodedFrame};
use crate::linux::engine::gstreamer::audio::AudioBranchBuilder;
use crate::linux::engine::gstreamer::audio::device::AudioDeviceFactory;
use crate::linux::engine::gstreamer::video::VideoBranchBuilder;
use crate::linux::engine::pipewire::DaemonEngineConnectionData;

const DEFAULT_CONFIG_INTERVAL: i32 = 1;
const DEFAULT_GST_LEAKY_DOWNSTREAM: &str = "2";
const DEFAULT_MAX_SIZE_BUFFER: u32 = 2;
const DEFAULT_MAX_SIZE_BYTES: u32 = 0;
const DEFAULT_MAX_SIZE_TIME_NS: u64 = 0;

/// Handles pipelines about audio
pub mod audio;
/// Saving functionality
pub mod save;
/// Handles video pipelines
pub mod video;

/// This type contains the parser and filter elements. The filter might be None
pub type ParserFilter = (gstreamer::Element, Option<gstreamer::Element>);

/// GStreamer related pipelines and methods
pub struct DaemonEngineGStreamer {
    /// The main gstreamer pipeline
    pub pipeline: GStreamerPipeline,
}

impl DaemonEngineGStreamer {
    /// Creates a new pipeline
    pub fn new() -> Result<Self, WayclipError> {
        // The GStreamerPipeline will already initialise gstreamer::init(), so we can safely call to
        // get the GLDisplayEGL
        let pipeline = GStreamerPipeline::new();
        Ok(Self { pipeline: pipeline })
    }

    /// Setting state to Null already tears down the whole pipeline
    pub fn stop(&mut self) -> Result<(), WayclipError> {
        self.pipeline.set_state(State::Null)?;
        Ok(())
    }

    /// This method sets up both video and audio pipeelines, as well as binding a gl display
    pub fn setup_gstreamer(
        &mut self,
        user_settings: &UserSettings,
        connection_data: &DaemonEngineConnectionData,
        manager: &PipewireManager,
        ring: Arc<Mutex<RingBuffer>>,
        health: Arc<CaptureHealth>,
    ) -> Result<(), WayclipError> {
        if user_settings.recording.video.codec.get_backend() == &CodecType::NVIDIA {
            let gl_display =
                gstreamer_gl_egl::GLDisplayEGL::new()?.upcast::<gstreamer_gl::GLDisplay>();
            self.pipeline.bind_gl_display(&gl_display)?;
        }

        self.setup_video(user_settings, connection_data, Arc::clone(&ring), health)?;
        self.setup_audio(user_settings, manager, Arc::clone(&ring))?;

        Ok(())
    }

    /// After setting up the pipeline, we can start it by setting clock to Zero and playing it
    pub async fn start(&mut self) -> Result<(), WayclipError> {
        self.pipeline.set_initial_time(ClockTime::ZERO)?;

        let pipeline_clone = self.pipeline.clone();

        tokio::task::spawn_blocking(move || {
            pipeline_clone.play_and_wait_ready(gstreamer::ClockTime::from_seconds(10))
        })
        .await
        .map_err(|e| WayclipError::Validation(e.to_string().into()))?
    }

    fn setup_video(
        &mut self,
        user_settings: &UserSettings,
        connection_data: &DaemonEngineConnectionData,
        ring: Arc<Mutex<RingBuffer>>,
        health: Arc<CaptureHealth>,
    ) -> Result<(), WayclipError> {
        let video_branch =
            VideoBranchBuilder::new(user_settings, connection_data, health).build()?;

        self.pipeline
            .add_and_link(video_branch.iter().collect::<Vec<&Element>>().as_slice())?;

        let video_appsink = GStreamerApp::build_app_sink();
        let video_appsink_ref = video_appsink.upcast_ref::<Element>();

        let last = self
            .pipeline
            .last_element()
            .ok_or_else(|| WayclipError::Error("No last video element".into()))?;

        self.pipeline.add(video_appsink_ref)?;
        self.pipeline.link(&last, video_appsink_ref)?;

        video_appsink.set_callbacks(self.build_callback(ring, ContentType::Video));

        Ok(())
    }

    fn setup_audio(
        &mut self,
        user_settings: &UserSettings,
        manager: &PipewireManager,
        ring: Arc<Mutex<RingBuffer>>,
    ) -> Result<(), WayclipError> {
        let audio_branch = AudioBranchBuilder::new(user_settings).build()?;

        self.pipeline
            .add_and_link(audio_branch.1.iter().collect::<Vec<&Element>>().as_slice())?;

        let audio_appsink = GStreamerApp::build_app_sink();
        let audio_appsink_ref = audio_appsink.upcast_ref::<Element>();

        let last = self
            .pipeline
            .last_element()
            .ok_or_else(|| WayclipError::Error("No last audio element".into()))?;

        self.pipeline.add(audio_appsink_ref)?;
        self.pipeline.link(&last, audio_appsink_ref)?;

        audio_appsink.set_callbacks(self.build_callback(ring, ContentType::Audio));

        AudioDeviceFactory::setup_devices(&self.pipeline, user_settings, &audio_branch.0, manager)?;

        Ok(())
    }

    fn build_callback(
        &self,
        ring: Arc<parking_lot::Mutex<RingBuffer>>,
        content_type: ContentType,
    ) -> AppSinkCallbacks {
        AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gstreamer::FlowError::Eos)?;
                let buffer_ref = sample.buffer().ok_or(gstreamer::FlowError::Error)?;

                let caps = sample.caps().map(|caps| caps.to_owned());
                let Some(raw_pts) = buffer_ref.pts().or_else(|| buffer_ref.dts()) else {
                    return Ok(gstreamer::FlowSuccess::Ok);
                };

                let segment_shift_ns: i64 = sample
                    .segment()
                    .and_then(|s| s.downcast_ref::<ClockTime>())
                    .and_then(|s| Option::<ClockTime>::from(s.to_running_time(raw_pts)))
                    .map(|rt| rt.nseconds() as i64 - raw_pts.nseconds() as i64)
                    .unwrap_or(0);
                let mut pts = ClockTime::from_nseconds(
                    (raw_pts.nseconds() as i64 + segment_shift_ns).max(0) as u64,
                );

                let mut ring = ring.lock();

                match content_type {
                    ContentType::Video => {
                        ring.video_last_instant = Some(Instant::now());
                        if ring.awaiting_video_resync || ring.awaiting_audio_resync {
                            if let Some(reference) = ring.video_resync_reference {
                                let off = (reference + ClockTime::from_mseconds(33)).nseconds()
                                    as i64
                                    - pts.nseconds() as i64;
                                ring.video_pts_offset_ns = off;
                                ring.audio_pts_offset_ns = off;
                            }
                            ring.awaiting_video_resync = false;
                            ring.awaiting_audio_resync = false;
                        }

                        let shifted = pts.nseconds() as i64 + ring.video_pts_offset_ns;
                        pts = ClockTime::from_nseconds(shifted.max(0) as u64);
                    }
                    ContentType::Audio => {
                        ring.audio_last_instant = Some(Instant::now());

                        if ring.awaiting_video_resync || ring.awaiting_audio_resync {
                            if let Some(reference) = ring.video_resync_reference {
                                let off = (reference + ClockTime::from_mseconds(33)).nseconds()
                                    as i64
                                    - pts.nseconds() as i64;
                                ring.video_pts_offset_ns = off;
                                ring.audio_pts_offset_ns = off;
                            }
                            ring.awaiting_video_resync = false;
                            ring.awaiting_audio_resync = false;
                        }

                        let shifted = pts.nseconds() as i64 + ring.audio_pts_offset_ns;
                        pts = ClockTime::from_nseconds(shifted.max(0) as u64);
                    }
                }

                if ring.video_first_pts.is_none()
                    && let ContentType::Video = content_type
                {
                    ring.video_first_pts = Some(pts);
                    ring.video_start_instant = Some(Instant::now());
                    log::debug!(
                        "First Video PTS Recieved: {}ms (raw {}ms, segment shift {}ms)",
                        pts.mseconds(),
                        raw_pts.mseconds(),
                        segment_shift_ns / 1_000_000
                    );
                    log::info!("Video OK")
                }

                if ring.audio_first_pts.is_none()
                    && let ContentType::Audio = content_type
                {
                    ring.audio_first_pts = Some(pts);
                    ring.audio_start_instant = Some(Instant::now());
                    log::debug!(
                        "First Audio PTS Recieved: {}ms (raw {}ms, segment shift {}ms)",
                        pts.mseconds(),
                        raw_pts.mseconds(),
                        segment_shift_ns / 1_000_000
                    );
                    log::info!("Audio OK")
                }

                let total_shift_ns = pts.nseconds() as i64 - raw_pts.nseconds() as i64;
                let dts = buffer_ref.dts().map(|d| {
                    ClockTime::from_nseconds((d.nseconds() as i64 + total_shift_ns).max(0) as u64)
                });
                let duration = buffer_ref.duration();
                let is_keyframe = match content_type {
                    ContentType::Video => !buffer_ref
                        .flags()
                        .contains(gstreamer::BufferFlags::DELTA_UNIT),
                    ContentType::Audio => true,
                };

                let frame = EncodedFrame::new(
                    EncodedFrame::compact(buffer_ref),
                    pts,
                    dts,
                    duration,
                    is_keyframe,
                );

                if let Some(caps) = caps {
                    if let ContentType::Video = content_type {
                        let dims = |c: &gstreamer::Caps| {
                            c.structure(0)
                                .map(|s| (s.get::<i32>("width").ok(), s.get::<i32>("height").ok()))
                        };
                        let changed = ring
                            .video_caps
                            .as_ref()
                            .is_some_and(|old| dims(old) != dims(&caps));
                        if changed {
                            log::warn!("video caps changed, flushing ring");
                            ring.flush_frames();
                        }
                        if changed || ring.video_caps.is_none() {
                            ring.video_caps = Some(caps);
                        }
                    } else if ring.audio_caps.is_none() {
                        ring.audio_caps = Some(caps);
                    }
                }

                let res = match content_type {
                    ContentType::Video => ring.push_video_frame(frame),
                    ContentType::Audio => ring.push_audio_frame(frame),
                };

                match res {
                    Ok(_) => Ok(gstreamer::FlowSuccess::Ok),
                    Err(e) => {
                        log::error!("Pushing {} frames error: {}", content_type, e);
                        Err(gstreamer::FlowError::Error)
                    }
                }
            })
            .build()
    }
}
