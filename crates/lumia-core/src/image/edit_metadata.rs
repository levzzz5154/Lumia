use std::path::Path;

use image::ImageDecoder as _;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportMetadata {
    pub icc_profile: Option<Vec<u8>>,
    pub exif: Option<Vec<u8>>,
}

pub fn read_export_metadata_from_path(path: &Path) -> ExportMetadata {
    let Ok(reader) = image::ImageReader::open(path) else {
        return ExportMetadata::default();
    };
    let Ok(reader) = reader.with_guessed_format() else {
        return ExportMetadata::default();
    };
    let Ok(mut decoder) = reader.into_decoder() else {
        return ExportMetadata::default();
    };
    let icc_profile = decoder.icc_profile().ok().flatten();
    let exif = decoder
        .exif_metadata()
        .ok()
        .flatten()
        .map(normalize_exif_orientation_to_one);
    ExportMetadata { icc_profile, exif }
}

/// Normalize the primary IFD0 TIFF Orientation tag (`0x0112`) to `1` (Normal)
/// so exported pixels that have already been oriented upright are not rotated
/// a second time by downstream viewers.
pub(super) fn normalize_exif_orientation_to_one(mut exif: Vec<u8>) -> Vec<u8> {
    let base = if exif.starts_with(b"Exif\0\0") { 6 } else { 0 };
    if exif.len() < base + 8 {
        return exif;
    }
    let little_endian = match &exif[base..base + 4] {
        b"II\x2a\x00" => true,
        b"MM\x00\x2a" => false,
        _ => return exif,
    };
    let ifd0_offset = read_u32(&exif[base + 4..base + 8], little_endian) as usize;
    let Some(ifd0) = base.checked_add(ifd0_offset) else {
        return exif;
    };
    if ifd0.saturating_add(2) > exif.len() {
        return exif;
    }
    let entry_count = usize::from(read_u16(&exif[ifd0..ifd0 + 2], little_endian));
    for index in 0..entry_count {
        let Some(entry) = ifd0
            .checked_add(2)
            .and_then(|start| start.checked_add(index.checked_mul(12)?))
        else {
            break;
        };
        if entry.saturating_add(12) > exif.len() {
            break;
        }
        let tag = read_u16(&exif[entry..entry + 2], little_endian);
        let field_type = read_u16(&exif[entry + 2..entry + 4], little_endian);
        let count = read_u32(&exif[entry + 4..entry + 8], little_endian);
        if tag == 0x0112 && field_type == 3 && count == 1 {
            let value_bytes = if little_endian {
                1_u16.to_le_bytes()
            } else {
                1_u16.to_be_bytes()
            };
            exif[entry + 8] = value_bytes[0];
            exif[entry + 9] = value_bytes[1];
            exif[entry + 10] = 0;
            exif[entry + 11] = 0;
            break;
        }
    }
    exif
}

fn read_u16(bytes: &[u8], little_endian: bool) -> u16 {
    let array = [bytes[0], bytes[1]];
    if little_endian {
        u16::from_le_bytes(array)
    } else {
        u16::from_be_bytes(array)
    }
}

fn read_u32(bytes: &[u8], little_endian: bool) -> u32 {
    let array = [bytes[0], bytes[1], bytes[2], bytes[3]];
    if little_endian {
        u32::from_le_bytes(array)
    } else {
        u32::from_be_bytes(array)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        export_decoded_image_with_metadata, read_exif_orientation_from_path, DecodedImage,
        ImageExportFormat,
    };

    #[test]
    fn normalizes_little_and_big_endian_exif_orientation_to_one() {
        let le_tiff = vec![
            b'I', b'I', 0x2a, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x00, 0x12, 0x01, 0x03, 0x00,
            0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let normalized_le = normalize_exif_orientation_to_one(le_tiff);
        assert_eq!(&normalized_le[18..22], &[0x01, 0x00, 0x00, 0x00]);

        let be_tiff = vec![
            b'M', b'M', 0x00, 0x2a, 0x00, 0x00, 0x00, 0x08, 0x00, 0x01, 0x01, 0x12, 0x00, 0x03,
            0x00, 0x00, 0x00, 0x01, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let normalized_be = normalize_exif_orientation_to_one(be_tiff);
        assert_eq!(&normalized_be[18..22], &[0x00, 0x01, 0x00, 0x00]);
    }

    #[test]
    fn export_preserves_icc_profile_and_normalizes_exif_orientation() {
        let image = DecodedImage {
            pixels_bgra8: vec![
                10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 1, 2, 3, 255,
            ],
            width: 2,
            height: 2,
        };
        let icc = b"fake-icc-profile-payload".to_vec();
        let exif_orientation_6 = vec![
            b'I', b'I', 0x2a, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x00, 0x12, 0x01, 0x03, 0x00,
            0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let metadata = ExportMetadata {
            icc_profile: Some(icc.clone()),
            exif: Some(exif_orientation_6),
        };

        let dir = tempfile::tempdir().unwrap();
        for format in [
            ImageExportFormat::Png,
            ImageExportFormat::Jpeg,
            ImageExportFormat::WebP,
        ] {
            let path = dir.path().join(format!("meta.{}", format.extension()));
            export_decoded_image_with_metadata(&image, &path, format, &metadata).unwrap();
            let read_back = read_export_metadata_from_path(&path);
            assert_eq!(
                read_back.icc_profile.as_deref(),
                Some(icc.as_slice()),
                "{format:?}"
            );
            assert!(read_back.exif.is_some(), "{format:?}");
            assert_eq!(read_exif_orientation_from_path(&path), 1, "{format:?}");
        }
    }
}
