//! Hardware video decoding through FFmpeg's `hwaccel` devices.
//!
//! A device is opened per reader for the first back-end of the platform that
//! the codec supports (Direct3D 11 or NVDEC on Windows, VA-API or NVDEC on
//! Linux, VideoToolbox on macOS). Decoded frames live on the GPU; they are
//! downloaded as NV12, which the compositor converts in its shader. Anything
//! that goes wrong falls back to software decoding.

use std::ptr;

use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi::{self, AVBufferRef, AVCodec, AVHWDeviceType};
use ffmpeg_next::{codec, frame};

/// `AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX`: the decoder takes a device and
/// manages its frames itself.
const METHOD_HW_DEVICE_CTX: i32 = 0x01;

/// Environment variable that turns hardware decoding off (`off`, `0`, `false`).
pub const HWACCEL_VARIABLE: &str = "VEGARS_HWACCEL";

/// Device types to try on this platform, best first.
pub fn candidates() -> &'static [AVHWDeviceType] {
    if cfg!(target_os = "windows") {
        &[AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA, AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA]
    } else if cfg!(target_os = "macos") {
        &[AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX]
    } else {
        &[AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA]
    }
}

/// Whether the user allows hardware decoding, given the value of [`HWACCEL_VARIABLE`].
pub fn is_enabled(setting: Option<&str>) -> bool {
    !matches!(setting.map(|value| value.trim().to_ascii_lowercase()).as_deref(), Some("off" | "0" | "false" | "no"))
}

/// Whether `codec` can decode on a device of type `kind`.
fn supports(codec: *const AVCodec, kind: AVHWDeviceType) -> bool {
    (0..)
        .map_while(|index| {
            // SAFETY: `codec` is a valid decoder; the function returns null past the last configuration.
            let config = unsafe { ffi::avcodec_get_hw_config(codec, index) };
            // SAFETY: a non-null configuration points to static codec data.
            (!config.is_null()).then(|| unsafe { ((*config).methods, (*config).device_type) })
        })
        .any(|(methods, device)| methods & METHOD_HW_DEVICE_CTX != 0 && device == kind)
}

/// Whether the pictures of `codec` can come out wrong of a device of type `kind`,
/// without any error. With NVDEC, they are those of a VP8 video that changes
/// size, as browsers record a window, and those of a few variants of MPEG-4.
fn gets_wrong(codec: codec::Id, kind: AVHWDeviceType) -> bool {
    kind == AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA && matches!(codec, codec::Id::VP8 | codec::Id::MPEG4)
}

/// An open hardware device.
pub struct HwDevice {
    device: *mut AVBufferRef,
    kind: AVHWDeviceType,
}

impl HwDevice {
    /// Open the first device of the platform that `codec` can decode on.
    pub fn open_for(codec: codec::Id) -> Option<Self> {
        let decoder = ffmpeg::decoder::find(codec)?;
        // SAFETY: the pointer of a found decoder is valid for the whole program.
        let decoder = unsafe { decoder.as_ptr() };
        let usable = |kind: &AVHWDeviceType| supports(decoder, *kind) && !gets_wrong(codec, *kind);
        candidates().iter().copied().filter(usable).find_map(|kind| {
            let mut device = ptr::null_mut();
            // SAFETY: `device` receives a new reference on success and stays null on failure.
            let status = unsafe { ffi::av_hwdevice_ctx_create(&mut device, kind, ptr::null(), ptr::null_mut(), 0) };
            (status >= 0 && !device.is_null()).then_some(Self { device, kind })
        })
    }

    /// Name of the back-end, for display.
    pub fn name(&self) -> &'static str {
        match self.kind {
            AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA => "Direct3D 11",
            AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA => "NVDEC",
            AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI => "VA-API",
            AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX => "VideoToolbox",
            _ => "GPU",
        }
    }

    /// Make a decoder context, not opened yet, decode on this device.
    pub fn attach(&self, context: &mut codec::context::Context) {
        // SAFETY: the context is valid and not opened; it takes its own
        // reference to the device, released with the context.
        unsafe { (*context.as_mut_ptr()).hw_device_ctx = ffi::av_buffer_ref(self.device) };
    }
}

impl Drop for HwDevice {
    fn drop(&mut self) {
        // SAFETY: `device` is the reference this value owns.
        unsafe { ffi::av_buffer_unref(&mut self.device) };
    }
}

/// Whether a decoded frame lives on the GPU.
pub fn is_hardware_frame(frame: &frame::Video) -> bool {
    // SAFETY: the frame wraps a valid `AVFrame`.
    unsafe { !(*frame.as_ptr()).hw_frames_ctx.is_null() }
}

/// Download a GPU frame into `target` (NV12 for 8-bit video), with its
/// timestamps and colour properties, and without what the file cuts out.
/// Returns whether it worked.
pub fn download(source: &frame::Video, target: &mut frame::Video) -> bool {
    // SAFETY: both frames are valid; `target` is emptied first, as the
    // transfer allocates its buffers.
    unsafe {
        ffi::av_frame_unref(target.as_mut_ptr());
        ffi::av_hwframe_transfer_data(target.as_mut_ptr(), source.as_ptr(), 0) >= 0
            && ffi::av_frame_copy_props(target.as_mut_ptr(), source.as_ptr()) >= 0
            && ffi::av_frame_apply_cropping(target.as_mut_ptr(), ffi::AV_FRAME_CROP_UNALIGNED as i32) >= 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_decoding_can_be_turned_off() {
        assert!(is_enabled(None));
        assert!(is_enabled(Some("on")));
        assert!(is_enabled(Some("")));
        for off in ["off", "OFF", " 0 ", "false", "no"] {
            assert!(!is_enabled(Some(off)), "{off}");
        }
    }

    #[test]
    fn every_platform_has_candidates() {
        assert!(!candidates().is_empty());
    }

    #[test]
    fn codecs_without_hardware_support_get_no_device() {
        crate::probe::init();
        // PNG is never decoded on a GPU.
        assert!(HwDevice::open_for(codec::Id::PNG).is_none());
        // Nor these on Windows, where NVDEC would be the only one to take them.
        for codec in [codec::Id::VP8, codec::Id::MPEG4] {
            assert!(!cfg!(windows) || HwDevice::open_for(codec).is_none(), "{codec:?}");
        }
    }
}
