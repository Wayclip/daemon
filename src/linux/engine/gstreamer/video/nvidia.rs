use wayclip_core::settings::recording::{UploadMethod, VideoCodec};

/// Nvidia specific methods, which is quite small and actually quite redundant?
pub struct VideoNvidia;

impl VideoNvidia {
    /// Check if current system has cuda/gl supported.
    /// we need to check this at start if user has nvidia + sysmem
    pub fn is_upload_method_supported(
        codec: &VideoCodec,
        upload_method: &UploadMethod,
    ) -> Result<(), String> {
        // TODO: Fix error types
        if upload_method == &UploadMethod::Direct {
            return Err(format!("invalid upload method"));
        }

        if let Err(e) = gstreamer::init() {
            return Err(format!("gstreamer::init failed: {e:?}"));
        }

        for element in upload_method.get_gstreamer_elements() {
            if gstreamer::ElementFactory::find(element).is_none() {
                return Err(format!("element `{element}` is missing"));
            }
        }

        let encoder = codec.get_encoder();
        let caps = gstreamer::Caps::builder("video/x-raw")
            .features([&upload_method.get_memory_type().to_string()])
            .build();

        match gstreamer::ElementFactory::find(&encoder).is_some_and(|f| {
            f.static_pad_templates().iter().any(|t| {
                t.direction() == gstreamer::PadDirection::Sink && t.caps().can_intersect(&caps)
            })
        }) {
            false => Err(format!(
                "`{}` does not accept {}",
                encoder,
                upload_method.get_memory_type()
            )),
            true => Ok(()),
        }
    }
}
