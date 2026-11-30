use std::{
    fs::File,
    io::{BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use uuid::Uuid;

use super::{
    heif::{read_bounded_file, MAX_HEIC_FILE_BYTES},
    metadata::{read_exif_metadata, read_exif_orientation_from_reader},
    orientation::oriented_dimensions,
    probe_animation_format_for_image,
};

use super::{
    is_supported_image_extension, requires_plugin_preview_extension, ColorDescription,
    ExifMetadata, ImageDocument, ImageFileMetadata, ImageLoadError, ImageMetadata, ImageProbe,
    ImageSource, PixelFormat, TransferFunction,
};

impl ImageDocument {
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        Self {
            id: Uuid::now_v7(),
            source: ImageSource::LocalPath(path.into()),
            metadata: None,
            heif_bytes: None,
        }
    }

    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, ImageLoadError> {
        Self::probe_from_path(path).map(|probe| probe.document)
    }

    pub fn probe_from_path(path: impl AsRef<Path>) -> Result<ImageProbe, ImageLoadError> {
        let path = path.as_ref();
        let mut probe = Self::probe_layout_from_path(path)?;
        if let Some(metadata) = probe.document.metadata.as_mut() {
            metadata.exif = Self::read_exif_metadata(path);
        }
        Ok(probe)
    }

    /// Probe only the information needed to choose a decode path. EXIF is
    /// intentionally left empty because reading it can scan a substantial
    /// amount of the source file and should not delay the first decoded frame.
    pub fn probe_layout_from_path(path: impl AsRef<Path>) -> Result<ImageProbe, ImageLoadError> {
        let path = path.as_ref();
        let file_metadata = std::fs::metadata(path).map_err(|source| {
            if source.kind() == std::io::ErrorKind::NotFound {
                ImageLoadError::NotFound(path.to_path_buf())
            } else {
                ImageLoadError::Io {
                    path: path.to_path_buf(),
                    source,
                }
            }
        })?;
        if !file_metadata.is_file() {
            return Err(ImageLoadError::NotAFile(path.to_path_buf()));
        }

        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .ok_or_else(|| ImageLoadError::MissingExtension(path.to_path_buf()))?;
        if !is_supported_image_extension(extension) {
            return Err(ImageLoadError::UnsupportedExtension(extension.to_owned()));
        }

        let (metadata, heif_bytes, guessed_format) = if extension.eq_ignore_ascii_case("svg")
            || requires_plugin_preview_extension(extension)
        {
            (None, None, None)
        } else if extension.eq_ignore_ascii_case("heic") || extension.eq_ignore_ascii_case("heif") {
            let file_bytes = read_bounded_file(path, MAX_HEIC_FILE_BYTES)?;
            let info = heic::ImageInfo::from_bytes(&file_bytes).map_err(|error| {
                ImageLoadError::HeifMetadata {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                }
            })?;

            (
                Some(ImageMetadata {
                    width: info.width,
                    height: info.height,
                    color: ColorDescription {
                        pixel_format: PixelFormat::Unknown,
                        transfer: TransferFunction::Unknown,
                        has_alpha: info.has_alpha,
                    },
                    format_name: Some("heif".into()),
                    exif: ExifMetadata::default(),
                }),
                Some(file_bytes),
                None,
            )
        } else {
            let file = File::open(path).map_err(|source| ImageLoadError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            let mut buf_reader = BufReader::new(file);
            let orientation = read_exif_orientation_from_reader(&mut buf_reader);
            buf_reader
                .seek(SeekFrom::Start(0))
                .map_err(|source| ImageLoadError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
            let reader = match image::ImageFormat::from_path(path) {
                Ok(format) => image::ImageReader::with_format(buf_reader, format),
                Err(_) => image::ImageReader::new(buf_reader),
            };
            let reader = reader
                .with_guessed_format()
                .map_err(|source| ImageLoadError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
            let guessed_format = reader.format();
            let format_name = guessed_format.map(|format| format!("{format:?}").to_lowercase());
            let (raw_width, raw_height) =
                reader
                    .into_dimensions()
                    .map_err(|source| ImageLoadError::Metadata {
                        path: path.to_path_buf(),
                        source,
                    })?;
            let (width, height) = oriented_dimensions(raw_width, raw_height, orientation);

            (
                Some(ImageMetadata {
                    width,
                    height,
                    color: ColorDescription {
                        pixel_format: PixelFormat::Unknown,
                        transfer: TransferFunction::Unknown,
                        has_alpha: false,
                    },
                    format_name,
                    exif: ExifMetadata::default(),
                }),
                None,
                guessed_format,
            )
        };

        let animation = if metadata.is_some() && heif_bytes.is_none() {
            probe_animation_format_for_image(path, guessed_format)?
        } else {
            None
        };

        Ok(ImageProbe {
            document: Self {
                id: Uuid::now_v7(),
                source: ImageSource::LocalPath(path.to_path_buf()),
                metadata,
                heif_bytes,
            },
            file: ImageFileMetadata {
                size_bytes: file_metadata.len(),
                modified: file_metadata.modified().ok(),
            },
            animation,
        })
    }

    pub fn read_exif_metadata(path: impl AsRef<Path>) -> ExifMetadata {
        read_exif_metadata(path.as_ref())
    }
}
