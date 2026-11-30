use std::{fs::File, io::Read, path::Path};

use super::{DecodeCancellation, DecodedImage, ImageLoadError};

pub(super) const MAX_HEIC_FILE_BYTES: u64 = 256 * 1024 * 1024;

pub(super) fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, ImageLoadError> {
    let file = File::open(path).map_err(|source| ImageLoadError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let declared_len = file
        .metadata()
        .map_err(|source| ImageLoadError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .len();
    if declared_len > max_bytes {
        return Err(ImageLoadError::MemoryLimit {
            bytes: declared_len,
            limit: max_bytes,
        });
    }
    let mut bytes = Vec::with_capacity(usize::try_from(declared_len).unwrap_or(0));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|source| ImageLoadError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if (bytes.len() as u64) > max_bytes {
        return Err(ImageLoadError::MemoryLimit {
            bytes: bytes.len() as u64,
            limit: max_bytes,
        });
    }
    Ok(bytes)
}

/// This compatibility bridge is intentionally isolated so it can later move
/// behind the official plugin boundary without affecting the document model.
pub fn decode_heic(file_bytes: &[u8]) -> Result<DecodedImage, ImageLoadError> {
    decode_heic_with_cancellation(file_bytes, &DecodeCancellation::default())
}

pub fn decode_heic_with_cancellation(
    file_bytes: &[u8],
    cancellation: &DecodeCancellation,
) -> Result<DecodedImage, ImageLoadError> {
    decode_heic_with_limits(file_bytes, u64::MAX, cancellation)
}

pub fn decode_heic_with_limits(
    file_bytes: &[u8],
    max_output_bytes: u64,
    cancellation: &DecodeCancellation,
) -> Result<DecodedImage, ImageLoadError> {
    if cancellation.is_cancelled() {
        return Err(ImageLoadError::Cancelled);
    }
    let info =
        heic::ImageInfo::from_bytes(file_bytes).map_err(|error| ImageLoadError::HeifMetadata {
            path: "(memory)".into(),
            message: error.to_string(),
        })?;
    let buffer_size = checked_heic_buffer_size(info.width, info.height, max_output_bytes)?;
    if cancellation.is_cancelled() {
        return Err(ImageLoadError::Cancelled);
    }

    let mut pixels_bgra8 = Vec::new();
    pixels_bgra8
        .try_reserve_exact(buffer_size)
        .map_err(|_| ImageLoadError::MemoryLimit {
            bytes: buffer_size as u64,
            limit: max_output_bytes,
        })?;
    pixels_bgra8.resize(buffer_size, 0);

    heic::DecoderConfig::default()
        .decode_request(file_bytes)
        .with_output_layout(heic::PixelLayout::Bgra8)
        .with_stop(cancellation)
        .decode_into(&mut pixels_bgra8)
        .map_err(|error| {
            if cancellation.is_cancelled() {
                ImageLoadError::Cancelled
            } else {
                ImageLoadError::HeifMetadata {
                    path: "(memory)".into(),
                    message: error.to_string(),
                }
            }
        })?;
    if cancellation.is_cancelled() {
        return Err(ImageLoadError::Cancelled);
    }
    Ok(DecodedImage {
        pixels_bgra8,
        width: info.width,
        height: info.height,
    })
}

fn checked_heic_buffer_size(
    width: u32,
    height: u32,
    max_output_bytes: u64,
) -> Result<usize, ImageLoadError> {
    let output_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .unwrap_or(u64::MAX);
    if output_bytes > max_output_bytes {
        return Err(ImageLoadError::MemoryLimit {
            bytes: output_bytes,
            limit: max_output_bytes,
        });
    }
    usize::try_from(output_bytes).map_err(|_| ImageLoadError::MemoryLimit {
        bytes: output_bytes,
        limit: max_output_bytes,
    })
}

pub fn decode_heic_thumbnail(file_bytes: &[u8]) -> Result<Option<DecodedImage>, ImageLoadError> {
    heic::DecoderConfig::default()
        .decode_thumbnail(file_bytes, heic::PixelLayout::Bgra8)
        .map(|thumbnail| {
            thumbnail.map(|thumbnail| DecodedImage {
                pixels_bgra8: thumbnail.data,
                width: thumbnail.width,
                height: thumbnail.height,
            })
        })
        .map_err(|error| ImageLoadError::HeifMetadata {
            path: "(memory)".into(),
            message: error.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn box_bytes(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn full_box(kind: &[u8; 4], version: u8, flags: [u8; 3], payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(4 + payload.len());
        body.push(version);
        body.extend_from_slice(&flags);
        body.extend_from_slice(payload);
        box_bytes(kind, &body)
    }

    fn minimal_heic_header(width: u32, height: u32) -> Vec<u8> {
        let ftyp = box_bytes(b"ftyp", b"heic\0\0\0\0mif1heic");
        let hdlr = full_box(
            b"hdlr",
            0,
            [0, 0, 0],
            b"\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0",
        );
        let pitm = full_box(b"pitm", 0, [0, 0, 0], &1_u16.to_be_bytes());
        let infe = full_box(
            b"infe",
            2,
            [0, 0, 0],
            &[0, 1, 0, 0, b'g', b'r', b'i', b'd', 0],
        );
        let mut iinf_payload = Vec::new();
        iinf_payload.extend_from_slice(&1_u16.to_be_bytes());
        iinf_payload.extend_from_slice(&infe);
        let iinf = full_box(b"iinf", 0, [0, 0, 0], &iinf_payload);

        let mut ispe_payload = Vec::new();
        ispe_payload.extend_from_slice(&width.to_be_bytes());
        ispe_payload.extend_from_slice(&height.to_be_bytes());
        let ispe = full_box(b"ispe", 0, [0, 0, 0], &ispe_payload);
        let ipco = box_bytes(b"ipco", &ispe);
        // 1 entry: item_id = 1, 1 association: essential=0, property_index=1
        let ipma = full_box(b"ipma", 0, [0, 0, 0], &[0, 0, 0, 1, 0, 1, 1, 1]);
        let mut iprp_payload = Vec::new();
        iprp_payload.extend_from_slice(&ipco);
        iprp_payload.extend_from_slice(&ipma);
        let iprp = box_bytes(b"iprp", &iprp_payload);

        let mut meta_payload = Vec::new();
        meta_payload.extend_from_slice(&hdlr);
        meta_payload.extend_from_slice(&pitm);
        meta_payload.extend_from_slice(&iinf);
        meta_payload.extend_from_slice(&iprp);
        let meta = full_box(b"meta", 0, [0, 0, 0], &meta_payload);

        let mut file = Vec::new();
        file.extend_from_slice(&ftyp);
        file.extend_from_slice(&meta);
        file
    }

    #[test]
    fn decode_heic_with_limits_rejects_oversized_dimensions_before_allocation() {
        assert!(matches!(
            checked_heic_buffer_size(65_536, 65_536, 96 * 1024 * 1024),
            Err(ImageLoadError::MemoryLimit {
                bytes: 17_179_869_184,
                limit: 100_663_296
            })
        ));

        let huge_header = minimal_heic_header(65_536, 65_536);
        let result = decode_heic_with_limits(
            &huge_header,
            64 * 1024 * 1024,
            &DecodeCancellation::default(),
        );
        assert!(matches!(
            result,
            Err(ImageLoadError::MemoryLimit {
                bytes: 17_179_869_184,
                limit: 67_108_864
            })
        ));
    }

    #[test]
    fn decode_heic_with_limits_respects_cancellation_and_file_read_cap() {
        let cancel = DecodeCancellation::default();
        cancel.cancel();
        assert!(matches!(
            decode_heic_with_limits(&[], 1024, &cancel),
            Err(ImageLoadError::Cancelled)
        ));

        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temp.path(), vec![0_u8; 32]).unwrap();
        assert!(matches!(
            read_bounded_file(temp.path(), 16),
            Err(ImageLoadError::MemoryLimit {
                bytes: 32,
                limit: 16
            })
        ));
        assert_eq!(read_bounded_file(temp.path(), 32).unwrap().len(), 32);
    }
}
