use gstreamer::Element;
use wayclip_core::models::error::WayclipError;
use wayclip_core::settings::recording::VideoCodec;

use crate::common::gst::GStreamer;
use crate::common::gst::caps::GStreamerCapsType;
use crate::common::gst::element::{
    GStreamerElement, GStreamerElementProperty, GStreamerElementPropertyValue, GStreamerElementType,
};
use crate::linux::engine::gstreamer::{DEFAULT_CONFIG_INTERVAL, ParserFilter};

/// Factory which creates the elements
pub struct VideoParserFactory;

impl VideoParserFactory {
    /// This will build using the VideoCodec to select the correct parser
    pub fn build(codec: &VideoCodec) -> Result<ParserFilter, WayclipError> {
        match codec {
            VideoCodec::H264(_) => Self::build_annex_b_parser(codec, GStreamerCapsType::VideoXH264),
            VideoCodec::H265(_) => Self::build_annex_b_parser(codec, GStreamerCapsType::VideoXH265),
            VideoCodec::AV1(_) => {
                let parser = GStreamerElement::new(codec.get_parser(), vec![]).build_element()?;

                Ok((parser, None))
            }
        }
    }

    fn build_annex_b_parser(
        codec: &VideoCodec,
        caps_type: GStreamerCapsType,
    ) -> Result<(Element, Option<Element>), WayclipError> {
        let parser = GStreamerElement::new(
            codec.get_parser(),
            vec![GStreamerElementProperty::new(
                "config-interval",
                GStreamerElementPropertyValue::typed(DEFAULT_CONFIG_INTERVAL),
            )],
        )
        .build_element()?;

        let caps = GStreamer::build_caps(caps_type);
        let caps_filter = GStreamer::build_element(GStreamerElementType::CapsFilter { caps })?;

        Ok((parser, Some(caps_filter)))
    }
}
