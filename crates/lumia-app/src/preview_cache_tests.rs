use std::time::{Duration, SystemTime};

use lumia_core::{ColorDescription, DecodedImage, ImageMetadata, PixelFormat, TransferFunction};

use super::*;

fn prepared(width: u32, height: u32, value: u8) -> PreparedImage {
    PreparedImage::from_decoded(DecodedImage {
        pixels_bgra8: vec![value; width as usize * height as usize * 4],
        width,
        height,
    })
}

fn metadata(width: u32, height: u32) -> ImageMetadata {
    ImageMetadata {
        width,
        height,
        color: ColorDescription {
            pixel_format: PixelFormat::U8,
            transfer: TransferFunction::Srgb,
            has_alpha: false,
        },
        format_name: Some("jpeg".into()),
        exif: Default::default(),
    }
}

fn file(seconds: u64) -> ImageFileMetadata {
    ImageFileMetadata {
        size_bytes: seconds,
        modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)),
    }
}

fn entry(value: u8, signature: u64) -> CachedPreview {
    CachedPreview::new(prepared(1, 1, value), metadata(1, 1), file(signature))
}

#[test]
fn lru_never_exceeds_the_byte_budget() {
    let mut cache = PreviewCache::new(8);
    cache.insert(PathBuf::from("a.jpg"), entry(1, 1), None);
    cache.insert(PathBuf::from("b.jpg"), entry(2, 2), None);
    assert!(cache.lookup(Path::new("a.jpg"), &file(1)).0.is_some());

    let released = cache.insert(PathBuf::from("c.jpg"), entry(3, 3), None);
    assert_eq!(released.len(), 1);
    assert!(cache.contains(Path::new("a.jpg")));
    assert!(!cache.contains(Path::new("b.jpg")));
    assert!(cache.contains(Path::new("c.jpg")));
    assert_eq!(cache.bytes(), 8);
}

#[test]
fn default_budget_holds_current_next_and_prev_12mp_previews_without_evicting_next() {
    let mut cache = PreviewCache::default();
    assert_eq!(PREVIEW_CACHE_BYTES, 96 * 1024 * 1024);

    // 2048x1536x4 = 12 MiB (preview of a 12MP 4:3 photo).
    let preview = |v: u8, sig: u64| {
        CachedPreview::new(prepared(2048, 1536, v), metadata(4000, 3000), file(sig))
    };
    let current = PathBuf::from("current.jpg");
    let next = PathBuf::from("next.jpg");
    let prev = PathBuf::from("prev.jpg");

    assert!(cache
        .insert_protecting(current.clone(), preview(1, 1), &[&current, &next])
        .is_empty());
    assert!(cache
        .insert_protecting(next.clone(), preview(2, 2), &[&current, &next])
        .is_empty());
    assert!(cache
        .insert_protecting(prev.clone(), preview(3, 3), &[&current, &next])
        .is_empty());

    assert!(cache.contains(&current));
    assert!(cache.contains(&next));
    assert!(cache.contains(&prev));
    assert_eq!(cache.bytes(), 3 * 2048 * 1536 * 4);
}

#[test]
fn tight_budget_protects_forward_neighbor_over_previous_preload() {
    let mut cache = PreviewCache::new(8);
    let current = PathBuf::from("current.jpg");
    let next = PathBuf::from("next.jpg");
    let prev = PathBuf::from("prev.jpg");

    cache.insert_protecting(current.clone(), entry(1, 1), &[&current, &next]);
    cache.insert_protecting(next.clone(), entry(2, 2), &[&current, &next]);
    let released = cache.insert_protecting(prev.clone(), entry(3, 3), &[&current, &next]);

    assert_eq!(released.len(), 1);
    assert!(cache.contains(&current));
    assert!(cache.contains(&next));
    assert!(!cache.contains(&prev));
    assert_eq!(cache.bytes(), 8);
}

#[test]
fn evict_path_removes_deleted_image_from_cache() {
    let mut cache = PreviewCache::new(16);
    let path = PathBuf::from("deleted.jpg");
    cache.insert(path.clone(), entry(1, 1), None);
    assert!(cache.contains(&path));
    assert!(cache.evict_path(&path).is_some());
    assert!(!cache.contains(&path));
    assert_eq!(cache.bytes(), 0);
}

#[test]
fn oversized_and_stale_entries_are_released() {
    let mut cache = PreviewCache::new(8);
    let oversized = CachedPreview::new(prepared(2, 2, 1), metadata(2, 2), file(1));
    assert_eq!(
        cache
            .insert(PathBuf::from("large.jpg"), oversized, None)
            .len(),
        1
    );
    assert_eq!(cache.bytes(), 0);

    cache.insert(PathBuf::from("a.jpg"), entry(1, 1), None);
    let (hit, released) = cache.lookup(Path::new("a.jpg"), &file(2));
    assert!(hit.is_none());
    assert_eq!(released.len(), 1);
    assert_eq!(cache.bytes(), 0);
}

#[test]
fn preloads_are_sequential_and_restart_cancels_old_work() {
    let mut state = PreviewPreloadState::default();
    state.restart([PathBuf::from("next.jpg"), PathBuf::from("previous.jpg")]);
    let old = state.next_job().unwrap();
    assert!(state.next_job().is_none());

    state.restart([PathBuf::from("new-next.jpg")]);
    assert!(old.cancellation.is_cancelled());
    assert!(!state.complete(old.generation));
    let current = state.next_job().unwrap();
    assert_eq!(current.path, PathBuf::from("new-next.jpg"));
    assert!(state.complete(current.generation));
}
