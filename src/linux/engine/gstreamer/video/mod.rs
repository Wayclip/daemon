use std::sync::Arc;

use gstreamer::Element;
use wayclip_core::models::error::WayclipError;
use wayclip_core::settings::UserSettings;

use crate::common::gst::GStreamer;
use crate::common::gst::app::DEFAULT_APPSRC_DO_TIMESTAMP;
use crate::common::gst::element::GStreamerElementType;
use crate::common::gst::guard::CaptureHealth;
use crate::linux::engine::gstreamer::video::encoder::VideoEncoderFactory;
use crate::linux::engine::gstreamer::video::parser::VideoParserFactory;
use crate::linux::engine::gstreamer::video::preprocessor::VideoPreprocessFactory;
use crate::linux::engine::gstreamer::{
    DEFAULT_GST_LEAKY_DOWNSTREAM, DEFAULT_MAX_SIZE_BUFFER, DEFAULT_MAX_SIZE_BYTES,
    DEFAULT_MAX_SIZE_TIME_NS,
};
use crate::linux::engine::pipewire::DaemonEngineConnectionData;

/// Handles all encoding
pub mod encoder;
/// Nvidia specific methods
pub mod nvidia;
/// Parsing options
pub mod parser;
/// Pre-processing selections
pub mod preprocessor;

/// This struct will handle and hold references and copies of other data
pub struct VideoBranchBuilder<'a> {
    user_settings: &'a UserSettings,
    connection_data: &'a DaemonEngineConnectionData,
    health: Arc<CaptureHealth>,
}

impl<'a> VideoBranchBuilder<'a> {
    /// Creates a new struct
    pub fn new(
        user_settings: &'a UserSettings,
        connection_data: &'a DaemonEngineConnectionData,
        health: Arc<CaptureHealth>,
    ) -> Self {
        Self {
            user_settings,
            connection_data,
            health,
        }
    }

    // SysMem + Software + UploadMethod -> RAM + x264env
    // SysMem + NVIDIA + UploadMethod -> RAM + nvh264enc
    // DMABuf + Software + X -> not acceptable
    // DMABuf + NVIDIA + Gl -> GPU + nvh264enc
    /// Builds the full video pipeline
    pub fn build(self) -> Result<Vec<Element>, WayclipError> {
        let (file_descriptor, node_id) = self.connection_data.extract_data()?;

        let pipewire_src = GStreamer::build_element(GStreamerElementType::VideoPipewireSrc {
            do_timestamp: DEFAULT_APPSRC_DO_TIMESTAMP,
            fd: file_descriptor,
            path: node_id.into(),
            keepalive_ms: 1000 / self.user_settings.recording.video.fps.0.max(1) as i32,
            always_copy: false,
        })?;

        let video_queue_1 = Self::build_queue()?;

        let (mut elements, pre_encode_caps) = VideoPreprocessFactory::build(
            pipewire_src,
            video_queue_1,
            self.user_settings,
            self.health,
        )?;

        let encoder = VideoEncoderFactory::build_encoder(self.user_settings)?;
        let (parser, parser_caps) =
            VideoParserFactory::build(&self.user_settings.recording.video.codec)?;

        elements.push(pre_encode_caps);
        elements.push(encoder);
        elements.push(parser);

        if let Some(caps) = parser_caps {
            elements.push(caps);
        }

        Ok(elements)

        //self.pipeline.add_and_link(
        //    video_pipeline
        //        .iter()
        //        .collect::<Vec<&gstreamer::Element>>()
        //        .as_slice(),
        //)?;

        //let video_appsink = GStreamerApp::build_app_sink();
        //let video_appsink_ref = video_appsink.upcast_ref::<gstreamer::Element>();

        //let last = self
        //    .pipeline
        //    .last_element()
        //    .ok_or_else(|| WayclipError::Video("No last video element".into()))?;
        //self.pipeline.add(video_appsink_ref)?;

        //self.pipeline.link(&last, video_appsink_ref)?;

        //// TODO:
        ////self.set_appsink_callbacks(&video_appsink, ContentType::Video)?;

        //Ok(())
    }

    fn build_queue() -> Result<Element, WayclipError> {
        Ok(GStreamer::build_element(
            GStreamerElementType::VideoQueue {
                buffers: DEFAULT_MAX_SIZE_BUFFER,
                bytes: DEFAULT_MAX_SIZE_BYTES,
                time: DEFAULT_MAX_SIZE_TIME_NS,
                leaky: DEFAULT_GST_LEAKY_DOWNSTREAM.into(),
            },
        )?)
    }
}
