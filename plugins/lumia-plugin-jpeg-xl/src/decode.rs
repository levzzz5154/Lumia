use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbaImage};
use jxl_oxide::{AllocTracker, EnumColourEncoding, JxlImage, RenderingIntent};
use lumia_plugin_api::{DecodePreviewParams, DecodePreviewResult, ImageOutput, PluginErrorKind};

const MAX_PREVIEW_SIDE: u32 = 4096;
const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_DECODE_ALLOC: usize = 256 * 1024 * 1024;

pub(crate) fn decode_preview(
    params: DecodePreviewParams,
) -> Result<DecodePreviewResult, DecodeError> {
    if params.max_width == 0
        || params.max_height == 0
        || params.max_width > MAX_PREVIEW_SIDE
        || params.max_height > MAX_PREVIEW_SIDE
    {
        return Err(DecodeError::InvalidBounds);
    }
    params
        .output_path
        .parent()
        .filter(|parent| parent.is_dir())
        .ok_or(DecodeError::InvalidOutputPath)?;

    let file = File::open(&params.input.path)?;
    if file.metadata()?.len() > MAX_INPUT_BYTES {
        return Err(DecodeError::ResourceLimit);
    }
    let mut jxl = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(MAX_DECODE_ALLOC))
        .read(file.take(MAX_INPUT_BYTES + 1))
        .map_err(DecodeError::from_jxl)?;
    if jxl.hdr_type().is_some() {
        return Err(DecodeError::HdrUnsupported);
    }
    let width = jxl.width();
    let height = jxl.height();
    if width == 0 || height == 0 {
        return Err(DecodeError::InvalidDimensions);
    }
    let decoded_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(16))
        .ok_or(DecodeError::ResourceLimit)?;
    if decoded_bytes > MAX_DECODE_ALLOC as u64 {
        return Err(DecodeError::ResourceLimit);
    }
    if jxl.pixel_format().has_black() {
        jxl.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    }

    let render = if jxl.num_loaded_keyframes() > 0 {
        jxl.render_frame(0)
    } else {
        jxl.render_loading_frame()
    }
    .map_err(DecodeError::from_jxl)?;
    let mut stream = render.stream();
    let frame_width = stream.width();
    let frame_height = stream.height();
    let channels = stream.channels() as usize;
    let sample_count = usize::try_from(frame_width)
        .ok()
        .zip(usize::try_from(frame_height).ok())
        .and_then(|(w, h)| w.checked_mul(h))
        .and_then(|pixels| pixels.checked_mul(channels))
        .ok_or(DecodeError::ResourceLimit)?;
    if sample_count > MAX_DECODE_ALLOC {
        return Err(DecodeError::ResourceLimit);
    }
    let mut samples = vec![0_u8; sample_count];
    stream.write_to_buffer(&mut samples);
    let image = samples_to_rgba(frame_width, frame_height, channels, samples)?;

    let (output_width, output_height) = bounded_dimensions(
        image.width(),
        image.height(),
        params.max_width,
        params.max_height,
    );
    let image = if (output_width, output_height) == image.dimensions() {
        image
    } else {
        image::imageops::resize(&image, output_width, output_height, FilterType::Triangle)
    };

    let partial = partial_path(&params.output_path);
    let write_result = (|| -> Result<(), DecodeError> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&partial)?;
        DynamicImage::ImageRgba8(image).write_to(&mut file, ImageFormat::Png)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&partial, &params.output_path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    write_result?;

    Ok(DecodePreviewResult {
        output: ImageOutput {
            path: params.output_path,
            media_type: Some("image/png".to_string()),
        },
        width: output_width,
        height: output_height,
        format_name: Some("JPEG XL".to_string()),
    })
}

fn samples_to_rgba(
    width: u32,
    height: u32,
    channels: usize,
    samples: Vec<u8>,
) -> Result<RgbaImage, DecodeError> {
    let rgba = match channels {
        4 => samples,
        3 => {
            let mut out = Vec::with_capacity((samples.len() / 3).saturating_mul(4));
            for rgb in samples.chunks_exact(3) {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            out
        }
        2 => {
            let mut out = Vec::with_capacity((samples.len() / 2).saturating_mul(4));
            for ga in samples.chunks_exact(2) {
                out.extend_from_slice(&[ga[0], ga[0], ga[0], ga[1]]);
            }
            out
        }
        1 => {
            let mut out = Vec::with_capacity(samples.len().saturating_mul(4));
            for gray in samples {
                out.extend_from_slice(&[gray, gray, gray, 255]);
            }
            out
        }
        _ => return Err(DecodeError::InvalidDimensions),
    };
    RgbaImage::from_raw(width, height, rgba).ok_or(DecodeError::InvalidDimensions)
}

fn bounded_dimensions(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    if width <= max_width && height <= max_height {
        return (width, height);
    }
    let scale = (max_width as f64 / width as f64).min(max_height as f64 / height as f64);
    (
        ((width as f64 * scale).floor() as u32).max(1),
        ((height as f64 * scale).floor() as u32).max(1),
    )
}

fn partial_path(output: &Path) -> PathBuf {
    let file_name = output
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("preview.png");
    output.with_file_name(format!("{file_name}.{}.part", uuid::Uuid::now_v7()))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DecodeError {
    #[error("preview bounds must be between 1 and {MAX_PREVIEW_SIDE} pixels")]
    InvalidBounds,
    #[error("preview output directory is unavailable")]
    InvalidOutputPath,
    #[error("JPEG XL image dimensions are invalid")]
    InvalidDimensions,
    #[error("HDR JPEG XL preview is not supported yet")]
    HdrUnsupported,
    #[error("JPEG XL image exceeds preview resource limits")]
    ResourceLimit,
    #[error("JPEG XL image could not be decoded")]
    Jxl(Box<dyn std::error::Error + Send + Sync + 'static>),
    #[error("could not read or write JPEG XL preview data")]
    Io(#[from] std::io::Error),
    #[error("JPEG XL preview PNG could not be encoded")]
    Image(#[from] image::ImageError),
}

impl DecodeError {
    fn from_jxl(error: Box<dyn std::error::Error + Send + Sync + 'static>) -> Self {
        let message = error.to_string().to_ascii_lowercase();
        if message.contains("memory") || message.contains("limit") {
            Self::ResourceLimit
        } else {
            Self::Jxl(error)
        }
    }

    pub(crate) fn kind(&self) -> PluginErrorKind {
        match self {
            Self::InvalidBounds | Self::ResourceLimit => PluginErrorKind::ResourceLimit,
            Self::HdrUnsupported => PluginErrorKind::UnsupportedFormat,
            Self::InvalidDimensions | Self::Jxl(_) => PluginErrorKind::CorruptImage,
            Self::InvalidOutputPath | Self::Io(_) => PluginErrorKind::PluginUnavailable,
            Self::Image(_) => PluginErrorKind::DecodeFailed,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use image::GenericImageView;
    use lumia_plugin_api::ImagePath;

    use super::*;
    use crate::probe::probe;

    const JXL_FIXTURE: &[u8] = &[
        0xff, 0x0a, 0x08, 0x70, 0x10, 0x09, 0x08, 0x02, 0x01, 0x00, 0xa4, 0x02, 0x4b, 0x18, 0x9b,
        0x9c, 0x71, 0x84, 0x03, 0x38, 0x80, 0x03, 0x38, 0x20, 0x4a, 0xc0, 0x39, 0x05, 0x01, 0x00,
        0x20, 0x44, 0x80, 0x08, 0x10, 0x01, 0x22, 0x40, 0xe4, 0xff, 0x91, 0x7b, 0xfa, 0x1e, 0x5a,
        0x67, 0x57, 0x55, 0x55, 0x55, 0x25, 0x49, 0x92, 0x10, 0x50, 0x77, 0x77, 0x77, 0x77, 0x77,
        0xff, 0xff, 0xff, 0xbf, 0x55, 0x6f, 0x66, 0x66, 0x66, 0x06, 0xfe, 0xdf, 0xbf, 0xe7, 0xbf,
        0x87, 0xc6, 0x9c, 0x73, 0xae, 0xb5, 0xcf, 0xbd, 0x49, 0x92, 0x24, 0x04, 0x54, 0x55, 0x55,
        0x55, 0x55, 0x55, 0xff, 0xff, 0xff, 0xcf, 0xbd, 0xaf, 0xbb, 0xbb, 0xbb, 0x1b, 0xfe, 0xdf,
        0xbf, 0xe7, 0xbf, 0x87, 0xc6, 0x9c, 0x73, 0xae, 0xb5, 0xcf, 0xbd, 0x49, 0x92, 0x24, 0x04,
        0x54, 0x55, 0x55, 0x55, 0x55, 0x55, 0xff, 0xff, 0xff, 0xcf, 0xbd, 0xaf, 0xbb, 0xbb, 0xbb,
        0x1b, 0xfe, 0xdf, 0xbf, 0xe7, 0xbf, 0x87, 0xc6, 0x9c, 0x73, 0xae, 0xb5, 0xcf, 0xbd, 0x49,
        0x92, 0x24, 0x04, 0x54, 0x55, 0x55, 0x55, 0x55, 0x55, 0xff, 0xff, 0xff, 0xcf, 0xbd, 0xaf,
        0xbb, 0xbb, 0xbb, 0xfb, 0x02, 0x21, 0x00, 0x78, 0xd0, 0x7a, 0x9c, 0xb9, 0x41, 0x06, 0x00,
        0x00,
    ];

    static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "lumia-jpeg-xl-{}-{nonce}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn probe_and_decode_write_a_bounded_png() {
        let dir = temp_dir();
        std::fs::create_dir(&dir).unwrap();
        let input = dir.join("input.jxl");
        let output = dir.join("preview.png");
        std::fs::write(&input, JXL_FIXTURE).unwrap();

        let probe = probe(&input).unwrap();
        assert_eq!((probe.width, probe.height), (Some(4), Some(2)));
        assert!(!probe.is_hdr);
        let result = decode_preview(DecodePreviewParams {
            input: ImagePath {
                path: input,
                media_type: Some("image/jxl".to_string()),
            },
            output_path: output.clone(),
            max_width: 2,
            max_height: 2,
        })
        .unwrap();

        assert_eq!((result.width, result.height), (2, 1));
        assert_eq!(image::open(output).unwrap().dimensions(), (2, 1));
        assert!(std::fs::read_dir(&dir).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".part")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_bounds_do_not_create_output() {
        let dir = temp_dir();
        std::fs::create_dir(&dir).unwrap();
        let input = dir.join("input.jxl");
        let output = dir.join("preview.png");
        std::fs::write(&input, JXL_FIXTURE).unwrap();

        for (max_width, max_height) in [(0, 2), (MAX_PREVIEW_SIDE + 1, 2)] {
            let result = decode_preview(DecodePreviewParams {
                input: ImagePath {
                    path: input.clone(),
                    media_type: None,
                },
                output_path: output.clone(),
                max_width,
                max_height,
            });
            assert!(matches!(result, Err(DecodeError::InvalidBounds)));
            assert!(!output.exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
