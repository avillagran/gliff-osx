//! Apple Metal 4:4:4 chroma split + VideoToolbox hardware H.264 encoding.

#[cfg(target_os = "macos")]
pub use macos_gpu::GpuEncoder;
#[cfg(not(target_os = "macos"))]
pub use unsupported::GpuEncoder;

#[cfg(not(target_os = "macos"))]
mod unsupported {
    use anyhow::{bail, Result};

    use crate::{
        capture::{CapturedFrame, SharedDevice},
        platform::{EncodedFrame, EncoderSettings},
    };

    pub struct GpuEncoder;

    impl GpuEncoder {
        pub const MAX_SIZE: (u32, u32) = (4096, 4096);

        pub fn probe(_device: &SharedDevice) -> Result<String> {
            bail!("hardware H.264 encoding requires macOS")
        }

        pub fn new(_device: SharedDevice, _settings: EncoderSettings, _dual: bool) -> Result<Self> {
            bail!("hardware H.264 encoding requires macOS")
        }

        pub fn encode(
            &mut self,
            _frame: &CapturedFrame,
            _force_keyframe: bool,
        ) -> Result<EncodedFrame> {
            bail!("hardware H.264 encoding requires macOS")
        }

        pub fn set_rate(&mut self, _bitrate: u32, _framerate: u32, _vbv_ms: u32) {}
    }
}

#[cfg(any(target_os = "macos", test))]
mod h264 {
    const START_CODE: [u8; 4] = [0, 0, 0, 1];

    fn find_start_code(bytes: &[u8]) -> Option<(usize, usize)> {
        let offset = bytes.windows(3).position(|b| b == [0, 0, 1])?;
        if offset > 0 && bytes[offset - 1] == 0 {
            Some((offset - 1, 4))
        } else {
            Some((offset, 3))
        }
    }

    fn annexb_nals(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8], usize)> {
        let length = bytes.len();
        std::iter::from_fn(move || loop {
            let (start, prefix_len) = find_start_code(bytes)?;
            let rest = &bytes[start + prefix_len..];
            let end = find_start_code(rest).map_or(rest.len(), |(s, _)| s);
            let mut nal = &rest[..end];
            bytes = &rest[end..];
            while let Some(without_zero) = nal.strip_suffix(&[0]) {
                nal = without_zero;
            }
            if !nal.is_empty() {
                return Some((nal, length - bytes.len()));
            }
        })
    }

    fn append_nal(bytes: &mut Vec<u8>, nal: &[u8]) {
        bytes.extend_from_slice(&START_CODE);
        bytes.extend_from_slice(nal);
    }

    /// Ensure every IDR access unit carries SPS/PPS NALUs in Annex-B order.
    pub(super) fn ensure_annexb_sps_pps(
        au: Vec<u8>,
        cached_sps: &mut Vec<u8>,
        cached_pps: &mut Vec<u8>,
    ) -> (Vec<u8>, bool) {
        let (mut sps_end, mut has_pps, mut is_idr) = (None, false, false);
        for (nal, end) in annexb_nals(&au) {
            match nal[0] & 0x1f {
                7 => {
                    sps_end = Some(end);
                    *cached_sps = nal.to_vec();
                }
                8 => {
                    has_pps = true;
                    *cached_pps = nal.to_vec();
                }
                5 => is_idr = true,
                _ => {}
            }
        }

        let add_sps = is_idr && sps_end.is_none() && !cached_sps.is_empty();
        let add_pps = is_idr && !has_pps && !cached_pps.is_empty();
        if !add_sps && !add_pps {
            return (au, is_idr);
        }

        let mut prefixed = Vec::with_capacity(au.len() + cached_sps.len() + cached_pps.len() + 8);
        let (before, after) = au.split_at(sps_end.unwrap_or(0));
        prefixed.extend_from_slice(before);
        if add_sps {
            append_nal(&mut prefixed, cached_sps);
        }
        if add_pps {
            append_nal(&mut prefixed, cached_pps);
        }
        prefixed.extend_from_slice(after);
        (prefixed, is_idr)
    }
}

#[cfg(target_os = "macos")]
mod macos_gpu {
    use std::ffi::{c_char, c_void};

    use anyhow::{bail, Result};

    use super::h264::ensure_annexb_sps_pps;
    use crate::capture::{CapturedFrame, SharedDevice};
    use crate::macos_ffi::{self, c_buf_to_string, GliffBuf};
    use crate::platform::{EncodedFrame, EncoderSettings};

    pub struct GpuEncoder {
        _device: SharedDevice,
        raw: *mut c_void,
        dual: bool,
        main_sps: Vec<u8>,
        main_pps: Vec<u8>,
        aux_sps: Vec<u8>,
        aux_pps: Vec<u8>,
    }

    // SAFETY: `GpuEncoder` is owned by a single session thread; its underlying
    // Objective-C Metal + VideoToolbox handles are only accessed via `&mut self`.
    unsafe impl Send for GpuEncoder {}

    impl GpuEncoder {
        pub const MAX_SIZE: (u32, u32) = (4096, 4096);

        pub fn probe(_device: &SharedDevice) -> Result<String> {
            let mut name_buf = [0 as c_char; 128];
            let mut err_buf = [0 as c_char; 256];
            // SAFETY: Valid writable C buffers with matching capacities.
            let rc = unsafe {
                macos_ffi::gliff_vt_probe(
                    name_buf.as_mut_ptr(),
                    name_buf.len(),
                    err_buf.as_mut_ptr(),
                    err_buf.len(),
                )
            };
            if rc != 0 {
                bail!("{}", c_buf_to_string(&err_buf));
            }
            Ok(c_buf_to_string(&name_buf))
        }

        pub fn new(device: SharedDevice, settings: EncoderSettings, dual: bool) -> Result<Self> {
            let mut err_buf = [0 as c_char; 256];
            // SAFETY: `device.raw_ptr()` is a live retained GliffMetalState handle
            // kept alive by `_device` for the entire lifetime of `GpuEncoder`.
            let raw = unsafe {
                macos_ffi::gliff_vt_encoder_create(
                    device.raw_ptr(),
                    settings.width,
                    settings.height,
                    settings.bitrate,
                    settings.framerate,
                    i32::from(dual),
                    err_buf.as_mut_ptr(),
                    err_buf.len(),
                )
            };
            if raw.is_null() {
                bail!("{}", c_buf_to_string(&err_buf));
            }
            Ok(Self {
                _device: device,
                raw,
                dual,
                main_sps: Vec::new(),
                main_pps: Vec::new(),
                aux_sps: Vec::new(),
                aux_pps: Vec::new(),
            })
        }

        pub fn set_rate(&mut self, bitrate: u32, framerate: u32, _vbv_ms: u32) {
            // SAFETY: `self.raw` is a valid VideoToolbox encoder handle owned by `self`.
            unsafe {
                macos_ffi::gliff_vt_encoder_set_rate(self.raw, bitrate, framerate);
            }
        }

        pub fn encode(
            &mut self,
            frame: &CapturedFrame,
            force_keyframe: bool,
        ) -> Result<EncodedFrame> {
            let mut main_buf = GliffBuf::default();
            let mut aux_buf = GliffBuf::default();
            let mut is_keyframe: i32 = 0;
            let mut err_buf = [0 as c_char; 256];
            // SAFETY: `self.raw` and `frame.pixel_buffer_ptr()` are live retained handles,
            // and out pointers are valid writable stack slots.
            let rc = unsafe {
                macos_ffi::gliff_vt_encoder_encode(
                    self.raw,
                    frame.pixel_buffer_ptr(),
                    i32::from(force_keyframe),
                    &mut main_buf,
                    &mut aux_buf,
                    &mut is_keyframe,
                    err_buf.as_mut_ptr(),
                    err_buf.len(),
                )
            };
            if rc != 0 {
                // SAFETY: Free any partial buffers if allocated.
                unsafe {
                    macos_ffi::gliff_buf_free(main_buf);
                    macos_ffi::gliff_buf_free(aux_buf);
                }
                bail!("{}", c_buf_to_string(&err_buf));
            }

            // SAFETY: `main_buf` was populated by `gliff_vt_encoder_encode`.
            let raw_main = unsafe { main_buf.into_vec() };
            let raw_aux = if self.dual {
                // SAFETY: `aux_buf` was populated by `gliff_vt_encoder_encode` in dual mode.
                Some(unsafe { aux_buf.into_vec() })
            } else {
                // SAFETY: `aux_buf` is either null or owned by us; safe to free once.
                unsafe { macos_ffi::gliff_buf_free(aux_buf) };
                None
            };

            let (main, main_idr) =
                ensure_annexb_sps_pps(raw_main, &mut self.main_sps, &mut self.main_pps);
            let aux = raw_aux.map(|buf| {
                let (au, _) = ensure_annexb_sps_pps(buf, &mut self.aux_sps, &mut self.aux_pps);
                au
            });
            Ok(EncodedFrame {
                main,
                aux,
                keyframe: is_keyframe != 0 || main_idr,
            })
        }
    }

    impl Drop for GpuEncoder {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                // SAFETY: `self.raw` was created by `gliff_vt_encoder_create` and is destroyed once.
                unsafe {
                    macos_ffi::gliff_vt_encoder_destroy(self.raw);
                }
                self.raw = std::ptr::null_mut();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::h264::ensure_annexb_sps_pps;

    #[test]
    fn injects_cached_sps_pps_on_subsequent_idr() {
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        let first = vec![
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, // SPS
            0, 0, 0, 1, 0x68, 0xEE, 0x3C, // PPS
            0, 0, 0, 1, 0x65, 0x88, // IDR
        ];
        let (out1, idr1) = ensure_annexb_sps_pps(first.clone(), &mut sps, &mut pps);
        assert!(idr1);
        assert_eq!(out1, first);

        // Second IDR missing SPS/PPS gets them reinjected automatically.
        let bare_idr = vec![0, 0, 0, 1, 0x65, 0x99];
        let (out2, idr2) = ensure_annexb_sps_pps(bare_idr, &mut sps, &mut pps);
        assert!(idr2);
        assert_eq!(
            out2,
            vec![
                0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0, 0, 0, 1, 0x65,
                0x99,
            ]
        );
    }
}
