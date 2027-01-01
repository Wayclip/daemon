use std::sync::Arc;

use gstreamer::{Caps, Element};
use wayclip_core::models::error::WayclipError;
use wayclip_core::settings::UserSettings;
use wayclip_core::settings::recording::{CodecType, UploadMethod, VideoMemoryType};

use crate::common::gst::GStreamer;
use crate::common::gst::caps::{GStreamerCapsType, VideoXRawFormat};
use crate::common::gst::element::GStreamerElementType;
use crate::common::gst::guard::{CaptureHealth, VideoBufferGuard};
use crate::linux::engine::gstreamer::CaptureMode;
use crate::linux::engine::gstreamer::video::nvidia::VideoNvidia;

/// This factory uses the correct backend to build the slightly more complex pre-processing pipeline
/// with alot of caps fiolters, upload methods and more
pub struct VideoPreprocessFactory;

impl VideoPreprocessFactory {
    // We will now not merge the two.
    fn source_caps(mode: CaptureMode) -> Caps {
        match mode {
            CaptureMode::SysMemory => GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
                width: None,
                height: None,
                framerate: None,
                format: None,
                // raw system memory -> no flags
                memory: None,
            }),
            CaptureMode::DMABuf => GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
                width: None,
                height: None,
                framerate: None,
                format: None,
                memory: Some(VideoMemoryType::DMABuf),
            }),
        }
    }

    /// Build the whole pipeline dependant on the CodecType
    pub fn build(
        pipewire_src: Element,
        video_queue: Element,
        user_settings: &UserSettings,
        health: Arc<CaptureHealth>,
    ) -> Result<(Vec<Element>, Element), WayclipError> {
        let codec = &user_settings.recording.video.codec;
        match codec.get_backend() {
            // if nvidia + dma -> directly to nvh264enc
            // if nvidia + sys -> through cudaupload/glupload
            CodecType::NVIDIA => {
                match user_settings.recording.video.capture_mode {
                    CaptureMode::DMABuf => {
                        if user_settings.recording.video.upload_method != UploadMethod::Gl {
                            return Err(WayclipError::Fatal("invalid upload method".into()).into());
                        }
                        Self::build_nvidia_dma(pipewire_src, video_queue, user_settings, health)
                    }
                    CaptureMode::SysMemory => {
                        // Since SysMemory we have to check if user has gl/cuda
                        // This will error FOR us if Direct is selected.
                        VideoNvidia::is_upload_method_supported(
                            codec,
                            &user_settings.recording.video.upload_method,
                        )
                        .map_err(|e| WayclipError::Fatal(e.into()))?;

                        Self::build_nvidia_sys(
                            pipewire_src,
                            video_queue,
                            user_settings,
                            health,
                            user_settings.recording.video.upload_method == UploadMethod::Cuda,
                        )
                    }
                }
            }
            CodecType::VAAPI => {
                Self::build_vaapi_pipeline(pipewire_src, video_queue, user_settings, health)
            }
            CodecType::Software => {
                Self::build_software_pipeline(pipewire_src, video_queue, user_settings)
            }
        }
    }

    fn build_nvidia_sys(
        pipewire_src: Element,
        video_queue: Element,
        user_settings: &UserSettings,
        health: Arc<CaptureHealth>,
        use_cuda: bool,
    ) -> Result<(Vec<Element>, Element), WayclipError> {
        let caps_1 = Self::source_caps(CaptureMode::SysMemory);
        let caps_filter_1 =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_1 })?;

        let element_type = if use_cuda {
            GStreamerElementType::CudaUpload
        } else {
            GStreamerElementType::GLUpload
        };

        let memory_type = if use_cuda {
            VideoMemoryType::CUDAMemory
        } else {
            VideoMemoryType::GLMemory
        };

        let videorate = GStreamer::build_element(GStreamerElementType::VideoRate)?;
        let caps_rate = GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
            width: None,
            height: None,
            framerate: Some(gstreamer::Fraction::new(
                user_settings.recording.video.fps.0 as i32,
                1,
            )),
            format: None,
            memory: None,
        });
        let caps_filter_rate =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_rate })?;

        let upload = GStreamer::build_element(element_type)?;
        VideoBufferGuard::attach(&upload, health);

        let mut elements = vec![
            pipewire_src,
            caps_filter_1,
            videorate,
            caps_filter_rate,
            video_queue,
            upload,
        ];

        if !use_cuda {
            let gl_convert_in = GStreamer::build_element(GStreamerElementType::GLColorConvert)?;
            let gl_scale = GStreamer::build_element(GStreamerElementType::GLColorScale)?;

            let caps_target_res = GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
                width: Some(user_settings.recording.video.resolution.width as i32),
                height: Some(user_settings.recording.video.resolution.height as i32),
                framerate: None,
                format: None,
                memory: Some(VideoMemoryType::GLMemory),
            });
            let caps_filter_res = GStreamer::build_element(GStreamerElementType::CapsFilter {
                caps: caps_target_res,
            })?;

            let gl_convert_out = GStreamer::build_element(GStreamerElementType::GLColorConvert)?;

            elements.extend([gl_convert_in, gl_scale, caps_filter_res, gl_convert_out]);
        }

        let format = if use_cuda {
            None
        } else {
            Some(VideoXRawFormat::NV12)
        };

        let caps_final = GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
            width: Some(user_settings.recording.video.resolution.width as i32),
            height: Some(user_settings.recording.video.resolution.height as i32),
            framerate: Some(gstreamer::Fraction::new(
                user_settings.recording.video.fps.0 as i32,
                1,
            )),
            format,
            memory: Some(memory_type),
        });
        let caps_filter_final =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_final })?;

        Ok((elements, caps_filter_final))
    }

    fn build_nvidia_dma(
        pipewire_src: Element,
        video_queue: Element,
        user_settings: &UserSettings,
        health: Arc<CaptureHealth>,
    ) -> Result<(Vec<Element>, Element), WayclipError> {
        let caps_1 = Self::source_caps(CaptureMode::DMABuf);
        let caps_filter_1 =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_1 })?;

        let videorate = GStreamer::build_element(GStreamerElementType::VideoRate)?;
        let caps_rate = GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
            width: None,
            height: None,
            framerate: Some(gstreamer::Fraction::new(
                user_settings.recording.video.fps.0 as i32,
                1,
            )),
            format: None,
            memory: Some(VideoMemoryType::DMABuf),
        });
        let caps_filter_rate =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_rate })?;

        let gl_upload = GStreamer::build_element(GStreamerElementType::GLUpload)?;
        VideoBufferGuard::attach(&gl_upload, health);

        let gl_color_convert = GStreamer::build_element(GStreamerElementType::GLColorConvert)?;

        let caps_2 = GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
            width: Some(user_settings.recording.video.resolution.width as i32),
            height: Some(user_settings.recording.video.resolution.height as i32),
            framerate: Some(gstreamer::Fraction::new(
                user_settings.recording.video.fps.0 as i32,
                1,
            )),
            format: Some(VideoXRawFormat::NV12),
            memory: Some(VideoMemoryType::GLMemory),
        });
        let caps_filter_2 =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_2 })?;

        Ok((
            vec![
                pipewire_src,
                caps_filter_1,
                videorate,
                caps_filter_rate,
                video_queue,
                gl_upload,
                gl_color_convert,
            ],
            caps_filter_2,
        ))
    }

    fn build_vaapi_pipeline(
        pipewire_src: Element,
        video_queue: Element,
        user_settings: &UserSettings,
        health: Arc<CaptureHealth>,
    ) -> Result<(Vec<Element>, Element), WayclipError> {
        let caps_1 = Self::source_caps(CaptureMode::DMABuf);
        let caps_filter_1 =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_1 })?;

        let vapostproc = GStreamer::build_element(GStreamerElementType::VAPostProc)?;
        VideoBufferGuard::attach(&vapostproc, health);

        let caps_2 = GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
            width: Some(user_settings.recording.video.resolution.width as i32),
            height: Some(user_settings.recording.video.resolution.height as i32),
            framerate: None,
            format: Some(VideoXRawFormat::NV12),
            memory: Some(VideoMemoryType::VAMemory),
        });
        let caps_filter_2 =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_2 })?;

        let videorate = GStreamer::build_element(GStreamerElementType::VideoRate)?;
        let caps_3 = GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
            width: None,
            height: None,
            framerate: Some(gstreamer::Fraction::new(
                user_settings.recording.video.fps.0 as i32,
                1,
            )),
            format: Some(VideoXRawFormat::NV12),
            memory: Some(VideoMemoryType::VAMemory),
        });
        let caps_filter_3 =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_3 })?;

        Ok((
            vec![
                // pipewire from main pipeline
                pipewire_src.clone(),
                caps_filter_1,
                // queue from main pipeline
                video_queue.clone(),
                vapostproc,
                caps_filter_2,
                videorate,
            ],
            caps_filter_3,
        ))
    }

    fn build_software_pipeline(
        pipewire_src: Element,
        video_queue: Element,
        user_settings: &UserSettings,
    ) -> Result<(Vec<Element>, Element), WayclipError> {
        let caps_1 = Self::source_caps(CaptureMode::SysMemory);
        let caps_filter_1 =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_1 })?;

        let videoconvert = GStreamer::build_element(GStreamerElementType::VideoConvert)?;
        let videoscale = GStreamer::build_element(GStreamerElementType::VideoScale)?;

        let caps_2 = GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
            width: Some(user_settings.recording.video.resolution.width as i32),
            height: Some(user_settings.recording.video.resolution.height as i32),
            framerate: None,
            format: Some(VideoXRawFormat::I420),
            memory: None,
        });
        let caps_filter_2 =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_2 })?;

        let videorate = GStreamer::build_element(GStreamerElementType::VideoRate)?;

        let caps_3 = GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
            width: None,
            height: None,
            framerate: Some(gstreamer::Fraction::new(
                user_settings.recording.video.fps.0 as i32,
                1,
            )),
            format: None,
            memory: None,
        });
        let caps_filter_3 =
            GStreamer::build_element(GStreamerElementType::CapsFilter { caps: caps_3 })?;

        Ok((
            vec![
                // pipewire from main pipeline
                pipewire_src.clone(),
                caps_filter_1,
                videorate,
                caps_filter_3,
                // queue from main pipeline
                video_queue.clone(),
                videoconvert,
                videoscale,
                caps_filter_2,
            ],
            GStreamer::build_element(GStreamerElementType::CapsFilter {
                caps: GStreamer::build_caps(GStreamerCapsType::VideoXRaw {
                    width: None,
                    height: None,
                    framerate: Some(gstreamer::Fraction::new(
                        user_settings.recording.video.fps.0 as i32,
                        1,
                    )),
                    format: None,
                    memory: None,
                }),
            })?,
        ))
    }
}
