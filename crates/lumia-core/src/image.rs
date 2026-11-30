mod animation;
mod document;
mod edit;
mod edit_metadata;
mod error;
mod formats;
mod heif;
mod large;
mod magic_kernel_sharp;
mod metadata;
mod orientation;
mod raster;
mod types;

pub use animation::{
    probe_animation_format, probe_animation_format_for_image, stream_animation_frames,
};
pub use edit::{
    apply_image_edit, export_decoded_image, export_decoded_image_with_metadata, CropRect,
    ImageEditError, ImageEditOperation, ImageEditPolicy, ImageExportFormat,
};
pub use edit_metadata::{read_export_metadata_from_path, ExportMetadata};
pub use error::ImageLoadError;
pub use formats::{
    extension_for_magic_bytes, extension_from_url, is_built_in_editable_extension,
    is_raw_image_extension, is_supported_image_extension, media_type_for_extension,
    requires_plugin_preview_extension, supported_image_extensions, supported_image_format_groups,
    ImageFormatGroup, RAW_IMAGE_EXTENSIONS, SUPPORTED_IMAGE_EXTENSIONS,
    SUPPORTED_IMAGE_FORMAT_GROUPS,
};
pub use heif::{
    decode_heic, decode_heic_thumbnail, decode_heic_with_cancellation, decode_heic_with_limits,
};
pub use large::decode_large_image_preview;
pub use large::LargeImageError;
pub use large::{
    build_large_image_raster, large_image_worker_count, LargeImageRaster, PixelBudget,
};
pub use large::{checked_bgra8_len, ImagePixelRect, LargeImagePolicy, TileCoordinate, TileLevel};
pub use magic_kernel_sharp::{
    resize_magic_kernel_sharp_region, resize_magic_kernel_sharp_region_with_cancellation,
};
pub use metadata::read_exif_orientation_from_path;
pub use raster::{
    decoded_image_from_rgba, load_decoded_image_from_path,
    load_decoded_image_from_path_with_policy, resize_bgra8, resize_decoded_image, rotate_bgra8,
    rotate_decoded_image,
};
pub use types::{
    AnimatedImageFormat, ColorDescription, DecodeCancellation, DecodePolicy, DecodedAnimationFrame,
    DecodedImage, ExifMetadata, GpsCoordinates, ImageDocument, ImageFileMetadata, ImageMetadata,
    ImageProbe, ImageSource, PixelFormat, TransferFunction,
};

#[cfg(test)]
mod tests;
