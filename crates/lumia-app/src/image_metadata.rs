use std::path::Path;

use gpui_kit::Context;
use lumia_core::{ExifMetadata, ImageDocument};

use crate::app::LumiaApp;

impl LumiaApp {
    pub(crate) fn install_exif_metadata(
        &mut self,
        generation: u64,
        path: &Path,
        exif: ExifMetadata,
        cx: &mut Context<Self>,
    ) {
        if !self.loads.is_current(generation) || self.image_path() != Some(path) {
            return;
        }
        if let Some(metadata) = self
            .viewer
            .document_mut()
            .and_then(|document| document.metadata.as_mut())
        {
            if merge_exif(&mut metadata.exif, exif) {
                cx.notify();
            }
        }
    }

    pub(crate) fn start_exif_metadata_load(
        &mut self,
        path: std::path::PathBuf,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let metadata_path = path.clone();
            let exif = cx
                .background_executor()
                .spawn(async move { ImageDocument::read_exif_metadata(&metadata_path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.install_exif_metadata(generation, &path, exif, cx);
            });
        })
        .detach();
    }
}

fn fill_missing<T>(slot: &mut Option<T>, incoming: Option<T>) -> bool {
    if slot.is_none() && incoming.is_some() {
        *slot = incoming;
        true
    } else {
        false
    }
}

fn merge_exif(existing: &mut ExifMetadata, incoming: ExifMetadata) -> bool {
    let mut changed = false;
    changed |= fill_missing(
        &mut existing.chroma_subsampling,
        incoming.chroma_subsampling,
    );
    changed |= fill_missing(&mut existing.color_space, incoming.color_space);
    changed |= fill_missing(&mut existing.camera_make, incoming.camera_make);
    changed |= fill_missing(&mut existing.camera_model, incoming.camera_model);
    changed |= fill_missing(&mut existing.lens, incoming.lens);
    changed |= fill_missing(&mut existing.software, incoming.software);
    changed |= fill_missing(&mut existing.date_taken, incoming.date_taken);
    changed |= fill_missing(&mut existing.flash, incoming.flash);
    changed |= fill_missing(&mut existing.focal_length, incoming.focal_length);
    changed |= fill_missing(&mut existing.exposure_time, incoming.exposure_time);
    changed |= fill_missing(&mut existing.exposure_bias, incoming.exposure_bias);
    changed |= fill_missing(&mut existing.aperture, incoming.aperture);
    changed |= fill_missing(&mut existing.iso, incoming.iso);
    changed |= fill_missing(&mut existing.exposure_program, incoming.exposure_program);
    changed |= fill_missing(&mut existing.metering_mode, incoming.metering_mode);
    changed |= fill_missing(&mut existing.gps, incoming.gps);
    changed |= fill_missing(&mut existing.gps_coordinates, incoming.gps_coordinates);
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_exif_preserves_existing_plugin_fields_against_empty_core_exif() {
        let mut existing = ExifMetadata {
            camera_make: Some("Fujifilm".into()),
            iso: Some("400".into()),
            ..ExifMetadata::default()
        };
        assert!(!merge_exif(&mut existing, ExifMetadata::default()));
        assert_eq!(existing.camera_make.as_deref(), Some("Fujifilm"));
        assert_eq!(existing.iso.as_deref(), Some("400"));

        let incoming = ExifMetadata {
            camera_make: Some("Other".into()),
            lens: Some("35mm f/1.4".into()),
            ..ExifMetadata::default()
        };
        assert!(merge_exif(&mut existing, incoming));
        assert_eq!(existing.camera_make.as_deref(), Some("Fujifilm"));
        assert_eq!(existing.lens.as_deref(), Some("35mm f/1.4"));
    }
}
