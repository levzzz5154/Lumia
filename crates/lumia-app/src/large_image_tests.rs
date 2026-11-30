use std::path::{Path, PathBuf};

use lumia_core::{DecodeCancellation, LargeImageError, TileCoordinate};

use super::*;

#[test]
fn large_raster_dispatch_excludes_plugin_and_heif_paths() {
    assert!(should_decode_large_image(Path::new("wide.png"), 9000, 100));
    assert!(should_decode_large_image(
        Path::new("dense.webp"),
        9000,
        9000
    ));
    assert!(!should_decode_large_image(
        Path::new("normal.jpg"),
        1000,
        800
    ));
    assert!(!should_decode_large_image(
        Path::new("wide.heic"),
        9000,
        9000
    ));
    assert!(!should_decode_large_image(
        Path::new("wide.psd"),
        9000,
        9000
    ));
}

#[test]
fn beginning_a_new_session_cancels_and_rejects_the_old_generation() {
    let mut session = LargeImageSession::<u8>::new(16);
    let old_cancellation = DecodeCancellation::default();
    session.begin(PathBuf::from("old.png"), 1, old_cancellation.clone());
    session.mark_preview_ready(1);
    assert!(session.is_preview_ready());

    session.begin(PathBuf::from("new.png"), 2, DecodeCancellation::default());
    assert!(old_cancellation.is_cancelled());
    assert!(!session.mark_preview_ready(1));
    assert!(!session.is_preview_ready());
    assert!(session.matches(2, Path::new("new.png")));
}

#[test]
fn visible_tiles_are_queued_before_prefetch_without_duplicates() {
    let mut session: LargeImageSession<u8> =
        LargeImageSession::with_limits(16, usize::MAX, LARGE_IMAGE_PIXEL_BUDGET_BYTES);
    session.begin(PathBuf::from("image.png"), 7, DecodeCancellation::default());
    let a = TileCoordinate::new(0, 0, 0);
    let b = TileCoordinate::new(0, 1, 0);
    let c = TileCoordinate::new(0, 2, 0);
    session.queue_tiles([a, b, a], [c, b]);
    assert_eq!(session.next_tile(), Some(a));
    assert_eq!(session.next_tile(), Some(b));
    assert_eq!(session.next_tile(), Some(c));
    assert_eq!(session.next_tile(), None);
}

#[test]
fn full_raster_build_is_started_only_on_demand() {
    let mut session = LargeImageSession::<u8>::new(16);
    session.begin(PathBuf::from("image.png"), 7, DecodeCancellation::default());
    assert!(session.raster().is_none());
    assert!(session.begin_raster_build());
    assert!(!session.begin_raster_build());
    session.finish_raster_build();
    assert!(session.begin_raster_build());
}

#[test]
fn failed_tile_keeps_preview_and_successful_tiles_obey_lru_budget() {
    let mut session = LargeImageSession::new(8);
    session.begin(PathBuf::from("image.png"), 3, DecodeCancellation::default());
    session.mark_preview_ready(3);
    let a = TileCoordinate::new(0, 0, 0);
    let b = TileCoordinate::new(0, 1, 0);
    assert!(session.complete_tile(3, a, None, 0));
    assert!(session.is_preview_ready());
    assert!(session.complete_tile(3, a, Some(1_u8), 8));
    assert!(session.complete_tile(3, b, Some(2_u8), 8));
    assert!(session.tile(&a).is_none());
    assert_eq!(session.tile(&b), Some(&2));
    assert_eq!(session.drain_retired_tiles().collect::<Vec<_>>(), vec![1]);
}

#[test]
fn pixel_budget_exhaustion_does_not_leak_active_tiles_or_strand_pending() {
    let mut session: LargeImageSession<u8> = LargeImageSession::with_limits(16, 4, 100);
    session.begin(PathBuf::from("huge.png"), 1, DecodeCancellation::default());
    let a = TileCoordinate::new(0, 0, 0);
    let b = TileCoordinate::new(0, 1, 0);
    session.queue_tiles([a, b], []);

    let (first_coord, _, first_permit) = session.next_tile_with_permit(80).unwrap();
    assert_eq!(first_coord, a);
    assert_eq!(session.active_tiles, 1);

    // Budget has 20 bytes left, so a 80-byte tile must not be popped or marked active.
    assert!(session.next_tile_with_permit(80).is_none());
    assert_eq!(session.active_tiles, 1);
    assert!(!session.pending.contains(&b));
    assert_eq!(session.visible_queue.front(), Some(&b));

    // Once the first permit drops, the second tile dispatches cleanly.
    drop(first_permit);
    let (second_coord, _, _second_permit) = session.next_tile_with_permit(80).unwrap();
    assert_eq!(second_coord, b);
    assert_eq!(session.active_tiles, 2);

    // Switching images recreates the pixel budget so an old permit cannot block the new session.
    session.begin(PathBuf::from("next.png"), 2, DecodeCancellation::default());
    session.queue_tiles([a], []);
    assert!(session.next_tile_with_permit(80).is_some());
}

#[test]
fn cancelled_tile_error_is_ignored_while_real_errors_are_recorded() {
    let mut session = LargeImageSession::<u8>::new(16);
    session.begin(PathBuf::from("image.png"), 4, DecodeCancellation::default());
    session.record_tile_error(4, &LargeImageError::Cancelled);
    assert!(session.detail_error().is_none());

    session.record_tile_error(4, &LargeImageError::InvalidPixelData);
    assert!(session.detail_error().is_some());
}

#[test]
fn tile_read_updates_lru_recency_in_production() {
    let mut session = LargeImageSession::new(8);
    session.begin(PathBuf::from("image.png"), 1, DecodeCancellation::default());
    let visible = TileCoordinate::new(0, 0, 0);
    let prefetch = TileCoordinate::new(0, 1, 0);
    let newer = TileCoordinate::new(0, 2, 0);
    assert!(session.complete_tile(1, visible, Some(1_u8), 4));
    assert!(session.complete_tile(1, prefetch, Some(2_u8), 4));

    assert_eq!(session.tile(&visible), Some(&1));
    assert!(session.complete_tile(1, newer, Some(3_u8), 4));
    assert_eq!(session.tile(&visible), Some(&1));
    assert!(session.tile(&prefetch).is_none());
    assert_eq!(session.tile(&newer), Some(&3));
}
