use anyhow::{bail, Context, Result};
use log::info;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
const V4L2_PIX_FMT_YUV420: u32 = u32::from_le_bytes(*b"YU12");
const V4L2_FIELD_NONE: u32 = 1;
const V4L2_COLORSPACE_REC709: u32 = 3;

#[cfg(target_pointer_width = "64")]
const VIDIOC_S_FMT: libc::c_ulong = 0xc0d0_5605;
#[cfg(target_pointer_width = "32")]
const VIDIOC_S_FMT: libc::c_ulong = 0xc0cc_5605;

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_field: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
union V4l2FormatUnion {
    pix: V4l2PixFormat,
    raw_data: [u8; 200],
    // Ensures 8-byte alignment on 64-bit matching kernel v4l2_window pointer field.
    _align: *const libc::c_void,
}

#[repr(C)]
struct V4l2Format {
    buf_type: u32,
    fmt: V4l2FormatUnion,
}

pub struct V4l2Writer {
    path: PathBuf,
    file: File,
    width: u32,
    height: u32,
    frame_size: usize,
}

impl V4l2Writer {
    pub fn open(path: &Path, width: u32, height: u32) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| {
                format!(
                    "failed to open V4L2 device {} (is v4l2loopback loaded? run `scrcpy-v4l2 setup`)",
                    path.display()
                )
            })?;

        let frame_size = (width as usize) * (height as usize) * 3 / 2;

        let mut fmt = V4l2Format {
            buf_type: V4L2_BUF_TYPE_VIDEO_OUTPUT,
            fmt: V4l2FormatUnion { raw_data: [0; 200] },
        };
        fmt.fmt.pix = V4l2PixFormat {
            width,
            height,
            pixelformat: V4L2_PIX_FMT_YUV420,
            field: V4L2_FIELD_NONE,
            bytesperline: width,
            sizeimage: frame_size as u32,
            colorspace: V4L2_COLORSPACE_REC709,
            priv_field: 0,
            flags: 0,
            ycbcr_enc: 0,
            quantization: 0,
            xfer_func: 0,
        };

        // SAFETY: V4l2Format matches kernel struct v4l2_format ABI verified against linux/videodev2.h.
        let rc = unsafe { libc::ioctl(file.as_raw_fd(), VIDIOC_S_FMT as _, &mut fmt) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            bail!(
                "VIDIOC_S_FMT failed on {} ({width}x{height} YUV420P): {err}",
                path.display()
            );
        }

        // SAFETY: pix was written by VIDIOC_S_FMT for V4L2_BUF_TYPE_VIDEO_OUTPUT.
        let negotiated = unsafe { fmt.fmt.pix };
        if negotiated.width != width || negotiated.height != height {
            bail!(
                "V4L2 device {} negotiated {}x{} instead of requested {}x{}",
                path.display(),
                negotiated.width,
                negotiated.height,
                width,
                height
            );
        }

        info!(
            "Opened persistent V4L2 output {} ({}x{} YU12, {} bytes/frame)",
            path.display(),
            negotiated.width,
            negotiated.height,
            frame_size
        );

        Ok(Self {
            path: path.to_path_buf(),
            file,
            width,
            height,
            frame_size,
        })
    }

    pub fn write_frame(&mut self, yuv420p: &[u8]) -> Result<()> {
        if yuv420p.len() != self.frame_size {
            bail!(
                "frame size mismatch: got {} bytes, expected {} ({}x{} YUV420P)",
                yuv420p.len(),
                self.frame_size,
                self.width,
                self.height
            );
        }
        self.file
            .write_all(yuv420p)
            .with_context(|| format!("failed writing video frame to {}", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn v4l2_format_abi_matches_linux_kernel() {
        assert_eq!(size_of::<V4l2PixFormat>(), 48);
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<V4l2Format>(), 208);
            assert_eq!(offset_of!(V4l2Format, fmt), 8);
        }
        #[cfg(target_pointer_width = "32")]
        {
            assert_eq!(size_of::<V4l2Format>(), 204);
            assert_eq!(offset_of!(V4l2Format, fmt), 4);
        }
    }
}
