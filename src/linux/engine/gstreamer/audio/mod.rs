use gstreamer::Element;
use wayclip_core::models::error::WayclipError;
use wayclip_core::settings::UserSettings;

use crate::common::gst::GStreamer;
use crate::common::gst::caps::GStreamerCapsType;
use crate::common::gst::element::{GStreamerElement, GStreamerElementType};

/// Has methods related to setting up an individual audio device
pub mod device;

const DEFAULT_AUDIO_CHANNELS: i32 = 2;

/// The factory which uses user settings to construct full audio pipeline
pub struct AudioBranchBuilder<'a> {
    user_settings: &'a UserSettings,
}

impl<'a> AudioBranchBuilder<'a> {
    /// Creates a new struct
    pub fn new(user_settings: &'a UserSettings) -> Self {
        Self { user_settings }
    }

    /// Build it!
    pub fn build(self) -> Result<(Element, Vec<Element>), WayclipError> {
        let mix = GStreamer::build_element(GStreamerElementType::AudioMixer)?;

        let convert = GStreamer::build_element(GStreamerElementType::AudioConvert)?;

        let caps = GStreamer::build_caps(GStreamerCapsType::AudioXRaw {
            rate: None,
            channels: DEFAULT_AUDIO_CHANNELS,
        });
        let caps_filter = GStreamer::build_element(GStreamerElementType::CapsFilter { caps })?;

        let encoder = GStreamerElement::new(
            self.user_settings.recording.audio.codec.get_encoder(),
            vec![],
        )
        .build_element()?;

        let parser = GStreamerElement::new(
            self.user_settings.recording.audio.codec.get_parser(),
            vec![],
        )
        .build_element()?;

        Ok((
            mix.clone(),
            vec![mix, convert, caps_filter, encoder, parser],
        ))
    }
}
