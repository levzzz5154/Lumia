use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::Context;
use lumia_core::{DecodeCancellation, DecodePolicy, ImageLoadError};

use crate::app::LumiaApp;
use crate::large_image::large_image_cache_dir;
use crate::load_state::PreparedImage;
use crate::util::{
    cleanup_large_image_cache_protecting, format_large_image_error, format_load_error,
    LARGE_IMAGE_DISK_CACHE_BYTES,
};

const LARGE_IMAGE_PREVIEW_EDGE: u32 = 2048;

impl LumiaApp {
    pub(super) fn start_current_large_image_decode(
        &mut self,
        path: PathBuf,
        generation: u64,
        cancellation: DecodeCancellation,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let preview_path = path.clone();
            let preview_cache = large_image_cache_dir();
            let preview_cancellation = cancellation.clone();
            let preview = cx
                .background_executor()
                .spawn(async move {
                    lumia_core::decode_large_image_preview(
                        &preview_path,
                        LARGE_IMAGE_PREVIEW_EDGE,
                        LARGE_IMAGE_PREVIEW_EDGE,
                        &preview_cache,
                        &preview_cancellation,
                    )
                    .map(PreparedImage::from_decoded)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if !this.loads.is_current(generation)
                    || !this.large_image.matches(generation, &path)
                {
                    return;
                }
                match preview {
                    Ok(preview) => {
                        let cached_image = preview.clone();
                        let cached_metadata = this
                            .viewer
                            .document()
                            .and_then(|document| document.metadata.clone());
                        let cached_file = this.loads.file_metadata().cloned();
                        this.install_current_image(generation, preview, None, cx);
                        this.release_retired_images(None, cx);
                        if let (Some(metadata), Some(file)) = (cached_metadata, cached_file) {
                            this.store_cached_preview(
                                path.clone(),
                                cached_image,
                                metadata,
                                file,
                                cx,
                            );
                        }
                        this.large_image.mark_preview_ready(generation);
                        this.loads.finish_decode(generation);
                        this.ui.error_message = None;
                        this.schedule_adjacent_preloads(cx);
                        cx.notify();
                    }
                    Err(_error) if cancellation.is_cancelled() => {}
                    Err(error) => {
                        this.clear_displayed_images(None, cx);
                        this.release_retired_images(None, cx);
                        this.loads.finish_decode(generation);
                        this.ui.error_message =
                            Some(format_large_image_error(this.settings.language, &error));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn start_large_image_raster_build(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.image_path().map(Path::to_path_buf) else {
            self.large_image.finish_raster_build();
            return;
        };
        let generation = self.large_image.generation();
        let Some(cancellation) = self.large_image.cancellation() else {
            self.large_image.finish_raster_build();
            return;
        };
        cx.spawn(async move |this, cx| {
            let raster_path = path.clone();
            let raster_cache = large_image_cache_dir();
            let raster_cancellation = cancellation.clone();
            let raster = cx
                .background_executor()
                .spawn(async move {
                    let raster = lumia_core::build_large_image_raster(
                        &raster_path,
                        &raster_cache,
                        &raster_cancellation,
                    )?;
                    let _ = cleanup_large_image_cache_protecting(
                        &raster_cache,
                        LARGE_IMAGE_DISK_CACHE_BYTES,
                        Some(raster.path()),
                    );
                    Ok(raster)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.large_image.matches(generation, &path) {
                    return;
                }
                match raster {
                    Ok(raster) => {
                        this.large_image.install_raster(generation, raster);
                        if !this.uses_magic_display() {
                            this.start_large_image_tile_jobs(cx);
                        }
                    }
                    Err(_error) if cancellation.is_cancelled() => {
                        this.large_image.finish_raster_build();
                    }
                    Err(error) => {
                        this.large_image.finish_raster_build();
                        this.large_image.record_detail_error(
                            generation,
                            format_large_image_error(this.settings.language, &error),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn start_current_decode(
        &mut self,
        path: PathBuf,
        generation: u64,
        heif_bytes: Option<Vec<u8>>,
        allow_full_decode: bool,
        cancellation: DecodeCancellation,
        cx: &mut Context<Self>,
    ) {
        let Some(heif_bytes) = heif_bytes else {
            self.loads.finish_decode(generation);
            self.clear_displayed_images(None, cx);
            self.release_retired_images(None, cx);
            self.ui.error_message = Some("HEIF image bytes are unavailable".into());
            cx.notify();
            return;
        };
        let heif_bytes = Arc::new(heif_bytes);
        cx.spawn(async move |this, cx| {
            let preview_bytes = heif_bytes.clone();
            let preview = cx
                .background_executor()
                .spawn(async move {
                    lumia_core::decode_heic_thumbnail(&preview_bytes)
                        .ok()
                        .flatten()
                        .map(PreparedImage::from_decoded)
                })
                .await;

            let should_continue = this
                .update(cx, |this, cx| {
                    if !this.loads.is_current(generation)
                        || this.image_path() != Some(path.as_path())
                    {
                        return false;
                    }
                    let has_preview = preview.is_some();
                    if let Some(preview) = preview {
                        this.install_current_image(generation, preview, None, cx);
                        this.release_retired_images(None, cx);
                        if this.viewer.rotation_quarter_turns() != 0 {
                            this.rebuild_rotated_image(None, cx);
                        }
                        cx.notify();
                    }
                    if !allow_full_decode {
                        this.loads.finish_decode(generation);
                        if !has_preview {
                            this.clear_displayed_images(None, cx);
                            this.release_retired_images(None, cx);
                            let bytes = this
                                .viewer
                                .document()
                                .and_then(|document| document.metadata.as_ref())
                                .map(|metadata| {
                                    u64::from(metadata.width)
                                        .saturating_mul(u64::from(metadata.height))
                                        .saturating_mul(4)
                                })
                                .unwrap_or(u64::MAX);
                            let limit = DecodePolicy::default().max_output_bytes;
                            this.ui.error_message =
                                Some(format_load_error(&ImageLoadError::MemoryLimit {
                                    bytes,
                                    limit,
                                }));
                            cx.notify();
                        }
                    }
                    true
                })
                .unwrap_or(false);
            if !should_continue || !allow_full_decode {
                return;
            }

            let decode_cancellation = cancellation.clone();
            let full_image = cx
                .background_executor()
                .spawn(async move {
                    lumia_core::decode_heic_with_cancellation(&heif_bytes, &decode_cancellation)
                        .map(PreparedImage::from_decoded)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if !this.loads.finish_decode(generation)
                    || this.image_path() != Some(path.as_path())
                {
                    return;
                }
                match full_image {
                    Ok(image) => {
                        this.install_current_image(generation, image, None, cx);
                        this.release_retired_images(None, cx);
                        this.ui.error_message = None;
                        if this.viewer.rotation_quarter_turns() != 0 {
                            this.rebuild_rotated_image(None, cx);
                        }
                    }
                    Err(_error) if cancellation.is_cancelled() => return,
                    Err(error) => {
                        this.clear_displayed_images(None, cx);
                        this.release_retired_images(None, cx);
                        this.ui.error_message = Some(format_load_error(&error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
