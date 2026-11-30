use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
};

use gpui_kit::{Context, Window};
use lumia_core::{DecodeCancellation, ImageDocument, ImageFileMetadata, ImageMetadata};

use crate::app::LumiaApp;
use crate::large_image::{large_image_cache_dir, should_decode_large_image};
use crate::load_state::PreparedImage;

pub(crate) const PREVIEW_CACHE_BYTES: usize = 96 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct CachedPreview {
    image: PreparedImage,
    metadata: ImageMetadata,
    file: ImageFileMetadata,
    bytes: usize,
}

impl CachedPreview {
    pub(crate) fn new(
        image: PreparedImage,
        metadata: ImageMetadata,
        file: ImageFileMetadata,
    ) -> Self {
        let bytes = image.byte_len();
        Self {
            image,
            metadata,
            file,
            bytes,
        }
    }

    pub(crate) fn image(&self) -> PreparedImage {
        self.image.clone()
    }

    pub(crate) fn metadata(&self) -> &ImageMetadata {
        &self.metadata
    }

    pub(crate) fn file(&self) -> &ImageFileMetadata {
        &self.file
    }
}

pub(crate) struct PreviewCache {
    capacity: usize,
    bytes: usize,
    entries: HashMap<PathBuf, CachedPreview>,
    lru: VecDeque<PathBuf>,
}

impl Default for PreviewCache {
    fn default() -> Self {
        Self::new(PREVIEW_CACHE_BYTES)
    }
}

impl PreviewCache {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            bytes: 0,
            entries: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    pub(crate) fn lookup(
        &mut self,
        path: &Path,
        file: &ImageFileMetadata,
    ) -> (Option<CachedPreview>, Vec<PreparedImage>) {
        let Some(entry) = self.entries.get(path).cloned() else {
            return (None, Vec::new());
        };
        if entry.file != *file {
            let released = self.remove(path).into_iter().collect();
            return (None, released);
        }
        self.touch(path);
        (Some(entry), Vec::new())
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.entries.contains_key(path)
    }

    pub(crate) fn evict_path(&mut self, path: &Path) -> Option<PreparedImage> {
        self.remove(path)
    }

    #[cfg(test)]
    pub(crate) fn insert(
        &mut self,
        path: PathBuf,
        entry: CachedPreview,
        pinned: Option<&Path>,
    ) -> Vec<PreparedImage> {
        let protected_arr: [&Path; 1];
        let protected: &[&Path] = match pinned {
            Some(pinned) => {
                protected_arr = [pinned];
                &protected_arr
            }
            None => &[],
        };
        self.insert_protecting(path, entry, protected)
    }

    pub(crate) fn insert_protecting(
        &mut self,
        path: PathBuf,
        entry: CachedPreview,
        protected: &[&Path],
    ) -> Vec<PreparedImage> {
        let mut released = self.remove(&path).into_iter().collect::<Vec<_>>();
        if entry.bytes > self.capacity {
            released.push(entry.image);
            return released;
        }

        self.bytes += entry.bytes;
        self.lru.push_back(path.clone());
        self.entries.insert(path, entry);
        released.extend(self.evict_to_budget(protected));
        released
    }

    #[cfg(test)]
    fn bytes(&self) -> usize {
        self.bytes
    }

    fn touch(&mut self, path: &Path) {
        self.lru.retain(|candidate| candidate != path);
        self.lru.push_back(path.to_path_buf());
    }

    fn remove(&mut self, path: &Path) -> Option<PreparedImage> {
        self.lru.retain(|candidate| candidate != path);
        let entry = self.entries.remove(path)?;
        self.bytes = self.bytes.saturating_sub(entry.bytes);
        Some(entry.image)
    }

    fn evict_to_budget(&mut self, protected: &[&Path]) -> Vec<PreparedImage> {
        let mut released = Vec::new();
        while self.bytes > self.capacity {
            let candidate = self
                .lru
                .iter()
                .find(|candidate| !protected.contains(&candidate.as_path()))
                .cloned()
                .or_else(|| {
                    self.lru
                        .iter()
                        .find(|candidate| {
                            protected
                                .first()
                                .is_none_or(|primary| candidate.as_path() != *primary)
                        })
                        .cloned()
                });
            let Some(candidate) = candidate else {
                break;
            };
            if let Some(image) = self.remove(&candidate) {
                released.push(image);
            }
        }
        released
    }
}

pub(crate) struct PreviewPreloadJob {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) cancellation: DecodeCancellation,
}

#[derive(Default)]
pub(crate) struct PreviewPreloadState {
    generation: u64,
    cancellation: Option<DecodeCancellation>,
    queue: VecDeque<PathBuf>,
    active: bool,
}

impl PreviewPreloadState {
    pub(crate) fn restart(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.cancel();
        let cancellation = DecodeCancellation::default();
        for path in paths {
            if !self.queue.contains(&path) {
                self.queue.push_back(path);
            }
        }
        self.cancellation = Some(cancellation);
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(cancellation) = self.cancellation.take() {
            cancellation.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
        self.queue.clear();
        self.active = false;
    }

    pub(crate) fn next_job(&mut self) -> Option<PreviewPreloadJob> {
        if self.active {
            return None;
        }
        let path = self.queue.pop_front()?;
        let cancellation = self.cancellation.clone()?;
        self.active = true;
        Some(PreviewPreloadJob {
            generation: self.generation,
            path,
            cancellation,
        })
    }

    pub(crate) fn complete(&mut self, generation: u64) -> bool {
        if !self.is_current(generation) {
            return false;
        }
        self.active = false;
        true
    }

    pub(crate) fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }
}

impl LumiaApp {
    pub(crate) fn cancel_preview_preloads(&mut self) {
        self.preview_preloads.cancel();
    }

    pub(crate) fn lookup_cached_preview(
        &mut self,
        path: &Path,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Option<CachedPreview> {
        if !self.preview_cache.contains(path) {
            return None;
        }
        let file = file_metadata(path)?;
        let (entry, released) = self.preview_cache.lookup(path, &file);
        self.release_cached_previews(released, window, cx);
        entry
    }

    pub(crate) fn evict_cached_preview(
        &mut self,
        path: &Path,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let Some(image) = self.preview_cache.evict_path(path) {
            self.release_cached_previews([image], window, cx);
        }
    }

    pub(crate) fn store_cached_preview(
        &mut self,
        path: PathBuf,
        image: PreparedImage,
        metadata: ImageMetadata,
        file: ImageFileMetadata,
        cx: &mut Context<Self>,
    ) {
        let current = self.image_path().map(Path::to_path_buf);
        let direction = if self.navigation_direction < 0 { -1 } else { 1 };
        let forward = current
            .as_deref()
            .and_then(|current| self.navigation.step_path(current, direction))
            .map(Path::to_path_buf);
        let mut protected = Vec::with_capacity(2);
        if let Some(current) = current.as_deref() {
            protected.push(current);
        }
        if let Some(forward) = forward.as_deref() {
            if !protected.contains(&forward) {
                protected.push(forward);
            }
        }
        let released = self.preview_cache.insert_protecting(
            path,
            CachedPreview::new(image, metadata, file),
            &protected,
        );
        self.release_cached_previews(released, None, cx);
    }

    pub(crate) fn schedule_adjacent_preloads(&mut self, cx: &mut Context<Self>) {
        if self.loads.is_decoding() {
            return;
        }
        let Some(current) = self.image_path().map(Path::to_path_buf) else {
            return;
        };

        let direction = if self.navigation_direction < 0 { -1 } else { 1 };
        let mut candidates = Vec::with_capacity(2);
        for step in [direction, -direction] {
            let Some(path) = self
                .navigation
                .step_path(&current, step)
                .map(Path::to_path_buf)
            else {
                continue;
            };
            if path != current
                && is_jpeg_path(&path)
                && !self.preview_cache.contains(&path)
                && !candidates.contains(&path)
            {
                candidates.push(path);
            }
        }

        self.preview_preloads.restart(candidates);
        self.start_next_preview_preload(cx);
    }

    fn start_next_preview_preload(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.preview_preloads.next_job() else {
            return;
        };
        let generation = job.generation;
        let path = job.path;
        let completion_cancellation = job.cancellation.clone();
        let worker_path = path.clone();
        let worker_cancellation = job.cancellation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let probe = ImageDocument::probe_layout_from_path(&worker_path).ok()?;
                    let metadata = probe.document.metadata?;
                    if !should_decode_large_image(&worker_path, metadata.width, metadata.height) {
                        return None;
                    }
                    let decoded = lumia_core::decode_large_image_preview(
                        &worker_path,
                        2048,
                        2048,
                        &large_image_cache_dir(),
                        &worker_cancellation,
                    )
                    .ok()?;
                    Some((PreparedImage::from_decoded(decoded), metadata, probe.file))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if !this.preview_preloads.complete(generation) {
                    return;
                }
                if !completion_cancellation.is_cancelled() {
                    if let Some((image, metadata, file)) = result {
                        this.store_cached_preview(path, image, metadata, file, cx);
                    }
                    this.start_next_preview_preload(cx);
                }
            });
        })
        .detach();
    }

    fn release_cached_previews(
        &mut self,
        images: impl IntoIterator<Item = PreparedImage>,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        for image in images {
            cx.drop_image(image.render_image(), window.as_deref_mut());
        }
    }
}

fn file_metadata(path: &Path) -> Option<ImageFileMetadata> {
    let metadata = std::fs::metadata(path).ok()?;
    metadata.is_file().then(|| ImageFileMetadata {
        size_bytes: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

fn is_jpeg_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg")
        })
}

#[cfg(test)]
#[path = "preview_cache_tests.rs"]
mod tests;
