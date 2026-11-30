use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lumia_core::{
    ColorDescription, DecodeCancellation, DecodePolicy, ExifMetadata, GpsCoordinates,
    ImageLoadError, ImageMetadata, PixelFormat, TransferFunction,
};
use lumia_plugin_api::{
    DecodePreviewParams, DecodePreviewResult, ImagePath, PluginImageMetadata, PluginManifest,
    ProbeParams, ProbeResult,
};
use lumia_plugin_host::{PluginHostError, PluginProcess};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::load_state::PreparedImage;
use crate::util::private_cache_subdir;

pub(crate) const MAX_PREVIEW_SIDE: u32 = 4096;
const PREVIEW_CACHE_BYTES: u64 = 512 * 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const DECODE_TIMEOUT: Duration = Duration::from_secs(120);
const TEMP_GRACE_PERIOD: Duration = Duration::from_secs(5 * 60);
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

pub(crate) struct ProfessionalPreview {
    pub(crate) image: PreparedImage,
    pub(crate) metadata: ImageMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ProfessionalDecodeError {
    #[error("unsupported format")]
    UnsupportedFormat,
    #[error("corrupt image")]
    CorruptImage,
    #[error("resource limit exceeded")]
    ResourceLimit,
    #[error("decode failed")]
    DecodeFailed,
    #[error("cancelled")]
    Cancelled,
    #[error("plugin unavailable")]
    PluginUnavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CachedProbeSidecar {
    width: Option<u32>,
    height: Option<u32>,
    format_name: Option<String>,
    metadata: Option<PluginImageMetadata>,
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn decode_professional_preview(
    path: &Path,
    manifest: &PluginManifest,
    cancellation: &DecodeCancellation,
) -> Result<ProfessionalPreview, ProfessionalDecodeError> {
    if cancellation.is_cancelled() {
        return Err(ProfessionalDecodeError::Cancelled);
    }
    let directory = private_cache_subdir("professional-previews");
    let key = preview_cache_key(path, manifest)?;
    let output_path = directory.join(format!("{key}.png"));
    let sidecar_path = directory.join(format!("{key}.meta.json"));

    if let Some(sidecar) = read_sidecar(&sidecar_path) {
        match load_valid_preview(&output_path, None, cancellation) {
            Ok(decoded) => {
                let metadata = build_image_metadata(&sidecar, &decoded);
                return Ok(ProfessionalPreview {
                    image: PreparedImage::from_decoded(decoded),
                    metadata,
                });
            }
            Err(ProfessionalDecodeError::Cancelled) => {
                return Err(ProfessionalDecodeError::Cancelled);
            }
            Err(_) => {}
        }
    }

    let mut process = PluginProcess::spawn(manifest).map_err(map_host_error)?;
    process.initialize_for(manifest).map_err(map_host_error)?;

    let input = ImagePath {
        path: path.to_path_buf(),
        media_type: Some(media_type(path).to_string()),
    };
    let probe: ProbeResult = process
        .request_interruptible(
            "image.probe",
            ProbeParams {
                input: input.clone(),
            },
            PROBE_TIMEOUT,
            || cancellation.is_cancelled(),
        )
        .map_err(map_host_error)?;
    if !probe.can_decode {
        return Err(ProfessionalDecodeError::UnsupportedFormat);
    }

    let temp_output = directory.join(format!("{key}.{}.tmp.png", Uuid::now_v7()));
    let mut temp_guard = TempFileGuard::new(temp_output.clone());
    let result: DecodePreviewResult = process
        .request_interruptible(
            "image.decode_preview",
            DecodePreviewParams {
                input,
                output_path: temp_output.clone(),
                max_width: MAX_PREVIEW_SIDE,
                max_height: MAX_PREVIEW_SIDE,
            },
            DECODE_TIMEOUT,
            || cancellation.is_cancelled(),
        )
        .map_err(map_host_error)?;
    validate_decode_result(&result, &temp_output)?;
    let decoded = load_valid_preview(
        &temp_output,
        Some((result.width, result.height)),
        cancellation,
    )?;

    replace_file(&temp_output, &output_path).map_err(|_| ProfessionalDecodeError::DecodeFailed)?;
    temp_guard.disarm();

    let sidecar = CachedProbeSidecar {
        width: probe.width,
        height: probe.height,
        format_name: probe.format_name,
        metadata: probe.metadata,
    };
    write_sidecar(&directory, &key, &sidecar_path, &sidecar);
    let _ = prune_cache_to(
        &directory,
        PREVIEW_CACHE_BYTES,
        &[output_path.as_path(), sidecar_path.as_path()],
    );

    let metadata = build_image_metadata(&sidecar, &decoded);
    Ok(ProfessionalPreview {
        image: PreparedImage::from_decoded(decoded),
        metadata,
    })
}

fn build_image_metadata(
    sidecar: &CachedProbeSidecar,
    decoded: &lumia_core::DecodedImage,
) -> ImageMetadata {
    ImageMetadata {
        width: sidecar.width.filter(|w| *w > 0).unwrap_or(decoded.width),
        height: sidecar.height.filter(|h| *h > 0).unwrap_or(decoded.height),
        color: ColorDescription {
            pixel_format: PixelFormat::U8,
            transfer: TransferFunction::Srgb,
            has_alpha: true,
        },
        format_name: sidecar.format_name.clone(),
        exif: plugin_exif(sidecar.metadata.clone()),
    }
}

fn read_sidecar(path: &Path) -> Option<CachedProbeSidecar> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_sidecar(directory: &Path, key: &str, final_path: &Path, sidecar: &CachedProbeSidecar) {
    let Ok(bytes) = serde_json::to_vec(sidecar) else {
        return;
    };
    let temp = directory.join(format!("{key}.{}.tmp.meta.json", Uuid::now_v7()));
    let mut guard = TempFileGuard::new(temp.clone());
    if fs::write(&temp, bytes).is_ok() && replace_file(&temp, final_path).is_ok() {
        guard.disarm();
    }
}

fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(error) => {
            if to.exists() {
                let _ = fs::remove_file(to);
                fs::rename(from, to)
            } else {
                Err(error)
            }
        }
    }
}

fn map_host_error(error: PluginHostError) -> ProfessionalDecodeError {
    match error {
        PluginHostError::Cancelled
        | PluginHostError::Rpc {
            kind: Some(lumia_plugin_api::PluginErrorKind::Cancelled),
            ..
        } => ProfessionalDecodeError::Cancelled,
        PluginHostError::Rpc {
            kind: Some(lumia_plugin_api::PluginErrorKind::UnsupportedFormat),
            ..
        } => ProfessionalDecodeError::UnsupportedFormat,
        PluginHostError::Rpc {
            kind: Some(lumia_plugin_api::PluginErrorKind::CorruptImage),
            ..
        } => ProfessionalDecodeError::CorruptImage,
        PluginHostError::Rpc {
            kind: Some(lumia_plugin_api::PluginErrorKind::ResourceLimit),
            ..
        } => ProfessionalDecodeError::ResourceLimit,
        PluginHostError::Spawn(_)
        | PluginHostError::Rpc {
            kind: Some(lumia_plugin_api::PluginErrorKind::PluginUnavailable),
            ..
        } => ProfessionalDecodeError::PluginUnavailable,
        _ => ProfessionalDecodeError::DecodeFailed,
    }
}

fn media_type(path: &Path) -> &'static str {
    let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
        return "application/octet-stream";
    };
    if lumia_core::is_raw_image_extension(extension) {
        "image/x-camera-raw"
    } else {
        lumia_core::media_type_for_extension(extension)
    }
}

fn validate_decode_result(
    result: &DecodePreviewResult,
    expected_path: &Path,
) -> Result<(), ProfessionalDecodeError> {
    if result.output.path != expected_path
        || result.output.media_type.as_deref() != Some("image/png")
        || result.width == 0
        || result.height == 0
        || result.width > MAX_PREVIEW_SIDE
        || result.height > MAX_PREVIEW_SIDE
    {
        return Err(ProfessionalDecodeError::DecodeFailed);
    }
    let metadata =
        fs::symlink_metadata(expected_path).map_err(|_| ProfessionalDecodeError::DecodeFailed)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(ProfessionalDecodeError::DecodeFailed);
    }
    Ok(())
}

fn load_valid_preview(
    path: &Path,
    expected_dimensions: Option<(u32, u32)>,
    cancellation: &DecodeCancellation,
) -> Result<lumia_core::DecodedImage, ProfessionalDecodeError> {
    let mut signature = [0_u8; 8];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut signature))
        .map_err(|_| ProfessionalDecodeError::CorruptImage)?;
    if &signature != PNG_SIGNATURE {
        return Err(ProfessionalDecodeError::CorruptImage);
    }
    let max_output_bytes = u64::from(MAX_PREVIEW_SIDE)
        .saturating_mul(u64::from(MAX_PREVIEW_SIDE))
        .saturating_mul(4);
    let policy = DecodePolicy {
        max_output_bytes,
        max_alloc_bytes: max_output_bytes.saturating_mul(2),
    };
    let decoded = lumia_core::load_decoded_image_from_path_with_policy(path, policy, cancellation)
        .map_err(|error| match error {
            ImageLoadError::Cancelled => ProfessionalDecodeError::Cancelled,
            ImageLoadError::MemoryLimit { .. } => ProfessionalDecodeError::ResourceLimit,
            _ => ProfessionalDecodeError::CorruptImage,
        })?;
    if decoded.width == 0
        || decoded.height == 0
        || decoded.width > MAX_PREVIEW_SIDE
        || decoded.height > MAX_PREVIEW_SIDE
        || expected_dimensions
            .is_some_and(|dimensions| dimensions != (decoded.width, decoded.height))
    {
        return Err(ProfessionalDecodeError::DecodeFailed);
    }
    Ok(decoded)
}

fn preview_cache_key(
    path: &Path,
    manifest: &PluginManifest,
) -> Result<String, ProfessionalDecodeError> {
    let metadata = fs::metadata(path).map_err(|_| ProfessionalDecodeError::DecodeFailed)?;
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let canonical_bytes = canonical.as_os_str().as_encoded_bytes();
    let mut hasher = Sha256::new();
    hasher.update((canonical_bytes.len() as u64).to_le_bytes());
    hasher.update(canonical_bytes);
    hasher.update(metadata.len().to_le_bytes());
    match metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
    {
        Some(duration) => {
            hasher.update([1_u8]);
            hasher.update(duration.as_secs().to_le_bytes());
            hasher.update(duration.subsec_nanos().to_le_bytes());
        }
        None => hasher.update([0_u8]),
    }
    hasher.update((manifest.id.len() as u64).to_le_bytes());
    hasher.update(manifest.id.as_bytes());
    hasher.update((manifest.version.len() as u64).to_le_bytes());
    hasher.update(manifest.version.as_bytes());
    hasher.update(MAX_PREVIEW_SIDE.to_le_bytes());
    Ok(hex::encode(hasher.finalize()))
}

fn prune_cache_to(
    directory: &Path,
    maximum_bytes: u64,
    protected: &[&Path],
) -> std::io::Result<()> {
    let now = SystemTime::now();
    let mut total = 0_u64;
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if !metadata.is_file() {
            continue;
        }
        let path = entry.path();
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.contains(".tmp.") {
            if now
                .duration_since(modified)
                .is_ok_and(|age| age > TEMP_GRACE_PERIOD)
            {
                let _ = fs::remove_file(path);
            }
            continue;
        }
        total = total.saturating_add(metadata.len());
        entries.push((modified, metadata.len(), path));
    }
    entries.sort_by_key(|(modified, _, _)| *modified);
    for (_, bytes, path) in entries {
        if total <= maximum_bytes {
            break;
        }
        if protected.iter().any(|pinned| *pinned == path) {
            continue;
        }
        if fs::remove_file(path).is_ok() {
            total = total.saturating_sub(bytes);
        }
    }
    Ok(())
}

fn plugin_exif(metadata: Option<PluginImageMetadata>) -> ExifMetadata {
    let Some(metadata) = metadata else {
        return ExifMetadata {
            color_space: Some("sRGB".into()),
            ..ExifMetadata::default()
        };
    };
    let altitude_meters = metadata
        .geo_coordinates
        .and_then(|coordinates| coordinates.altitude_meters);
    let gps_coordinates = metadata.geo_coordinates.and_then(|coordinates| {
        GpsCoordinates::from_degrees(coordinates.latitude, coordinates.longitude)
    });

    ExifMetadata {
        color_space: Some("sRGB".into()),
        camera_make: metadata.camera_make,
        camera_model: metadata.camera_model,
        lens: metadata.lens,
        date_taken: metadata.date_taken,
        focal_length: metadata
            .focal_length_mm
            .map(|value| format!("{value:.2}mm")),
        exposure_time: metadata.exposure_time_seconds.map(format_exposure_time),
        aperture: metadata
            .aperture_f_number
            .map(|value| format!("f/{value:.1}")),
        iso: metadata.iso.map(|value| value.to_string()),
        gps: gps_coordinates.map(|coordinates| {
            let mut value = format!(
                "{:.6}, {:.6}",
                coordinates.latitude_degrees(),
                coordinates.longitude_degrees()
            );
            if let Some(altitude) = altitude_meters {
                value.push_str(&format!(", {altitude:.1}m"));
            }
            value
        }),
        gps_coordinates,
        ..ExifMetadata::default()
    }
}

fn format_exposure_time(seconds: f64) -> String {
    if seconds > 0.0 && seconds < 1.0 {
        format!("{seconds:.3}s (1/{:.0})", (1.0 / seconds).round())
    } else {
        format!("{seconds:.1} s")
    }
}

#[cfg(test)]
#[path = "professional_preview_tests.rs"]
mod tests;
