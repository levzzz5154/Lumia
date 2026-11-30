# AGENTS.md

## Project Intent

Lumia is a small, polished, high-performance, cross-platform image viewer for everyday users and professional users such as photographers, UI designers, and engineers. The product should feel fast for ordinary image browsing while still leaving room for professional preview formats and extensibility.

The core app must stay small, fast, low-memory, stable, and maintainable. Startup, first image open, folder navigation, zooming, panning, rotation, and metadata display are core quality bars. Heavy decoders, AI, batch processing, and model SDKs must stay outside the core process unless an explicit ADR moves a narrowly scoped capability into core.

Product capability layers:

1. Core viewer: image preview; zoom, pan, and display rotation; GPU/CPU display resampling (including Magic Kernel Sharp and Pixel View); side-by-side image comparison; image information and EXIF display; ComfyUI workflow & bounding-box inspection; folder browsing; fast preview for common formats.
2. Built-in light editing: non-destructive or copy-export operations only, including rotate, crop, resize, and metadata-preserving atomic export copy.
3. Official bundled plugins: professional and heavier default capabilities such as Photoshop (PSD/PSB), JPEG XL, and JPEG 2000 preview behind the stdio JSON-RPC plugin boundary.
4. Optional official & third-party plugins: Camera RAW (`lumia-plugin-raw` via LibRaw native bridge), Annotation (`lumia-plugin-annotation`), and future advanced/AI plugins installed from Ed25519-signed `.lumiaplugin` packages.

Current transition note: `lumia-core` currently contains HEIC/HEIF decode support. Treat this as a compatibility bridge, not a precedent for adding more heavy decoders to core.

## Workspace Structure

```
crates/
  lumia-core/src/              -- UI-independent viewer domain (leaf crate)
    lib.rs                     -- module declarations and re-exports only
    image.rs + image/          -- facade; formats, EXIF orientation, metadata, raster,
                                  HEIC bridge, animation, edit/export, Magic Kernel Sharp,
                                  large-image tiled/disk cache
    comfyui/                   -- ComfyUI PNG/WebP chunk extraction, workflow parser,
                                  Kahn topological layout, prompt & bbox extractors
    annotation.rs              -- annotation document model & rotation
    annotation_text.rs         -- embedded font text rasterizer (non-zero winding)
    navigation.rs              -- FolderNavigation scanning and natural-order traversal
    viewer.rs, viewport.rs     -- ViewerSession, FitMode, viewport math
    settings.rs, task.rs       -- settings and task models

  lumia-plugin-api/src/        -- pure plugin protocol & manifest types (leaf crate)
  lumia-plugin-host/src/       -- process transport, env sanitization, permission & UI
                                  validation, Ed25519 package/catalog security domain
  lumia-app/src/               -- GPUI desktop application (sole integration point)
    main.rs, bootstrap.rs      -- thin CLI/actions skeleton and GPUI window startup
    app.rs, ui_state.rs        -- LumiaApp state composition and UI state
    render.rs, status_bar*.rs  -- root Render, viewer surface, status bar & overlays
    gpu_*.rs, gpu_resample.wgsl-- wgpu separable resampling, pixel view/grid, composite
    display_resample*.rs,      -- CPU/GPU resampling orchestration & Magic Kernel Sharp
    magic_display*.rs, resample_job.rs
    image_loading*.rs,         -- async decode, preload, preview/tile/large-image caches
    load_state.rs, common_decode.rs, large_image*.rs, tile_cache.rs, preview_cache*.rs
    professional_*.rs          -- plugin-backed RAW/PSD/JXL/JP2 preview orchestration
    comparison*.rs             -- side-by-side comparison mode & synced transforms
    comfy_workflow*.rs         -- ComfyUI node graph, inspector & bbox overlay UI
    editing*.rs, edit_discard.rs, crop_overlay.rs -- built-in crop/resize UI
    annotation_*.rs, plugin_*.rs -- annotation canvas, export, plugin session/controls
    community_*.rs, update_check*.rs -- scoped async HTTP catalog & verified updater (ADR 0008)
    settings_*.rs, preferences.rs -- settings modal tabs and shortcut binding management
    shell.rs + shell/          -- OS integration (file associations, Explorer thumbnail reg)
    single_instance*.rs        -- Unix socket (0600 + peer UID) / Windows named pipe IPC
    i18n.rs + i18n/            -- exhaustive English & Chinese translation tables
    persistence.rs, palette.rs, widgets.rs, util.rs

Auxiliary Crates (standalone, zero workspace crate dependencies):
  crates/lumia-setup/          -- Windows bootstrapper executable embedding the WiX MSI
                                  and cleaning up legacy per-machine installs
  crates/lumia-svg-thumbnail/  -- Windows in-process COM IThumbnailProvider DLL loaded
                                  into explorer.exe / dllhost.exe; pins resvg/usvg 0.48
                                  to match gpui-ce so only one copy exists in Cargo.lock

Plugins (each depends only on lumia-plugin-api):
  plugins/lumia-plugin-photoshop/   -- bundled PSD/PSB preview plugin
  plugins/lumia-plugin-jpeg-xl/     -- bundled JPEG XL preview plugin
  plugins/lumia-plugin-jpeg2000/    -- bundled JPEG 2000 preview plugin
  plugins/lumia-plugin-raw/         -- optional LibRaw C++ bridge preview plugin
  plugins/lumia-plugin-annotation/  -- optional annotation tool & panel plugin
  plugins/lumia-plugin-sample/      -- minimal reference stdio JSON-RPC plugin
```

## Crate Dependency Graph

```
lumia-app ──────> lumia-core                (leaf crate)
    │
    └──────> lumia-plugin-host ──> lumia-plugin-api   (leaf crate)

plugins/* ──────────────────────> lumia-plugin-api
lumia-setup                       (standalone Windows crate)
lumia-svg-thumbnail               (standalone Windows COM cdylib)
```

- No cyclic dependencies.
- `lumia-core` and `lumia-plugin-api` are leaf crates.
- `lumia-app` is the sole integration point.

## Architecture Rules

- Use Rust and GPUI (`gpui-ce/gpui-component` pinned by commit `rev`, see [ADR 0008](docs/adr/0008-networking-and-gpui-ce-in-lumia-app.md)) for the desktop application.
- Keep UI code in `crates/lumia-app` thin; put reusable viewer state, format classification, image codecs, and ComfyUI domain logic in `crates/lumia-core`, and plugin transport/package verification in `crates/lumia-plugin-host`.
- Keep the core viewer path optimized for startup time, open latency, memory use, and crash isolation.
- Networking in `lumia-app` is permitted only for the explicitly scoped async features in ADR 0008 (verified self-update, opt-in startup community catalog, user-initiated Open URL), with mandatory timeouts, byte limits, and fail-closed verification. Do not add heavy decoders, AI, batch-processing, or model SDKs to `lumia-app`.
- Do not add new heavy/professional format decoders to `lumia-core`; route them through official plugins unless an ADR explicitly approves a core exception.
- All plugin-facing request and response shapes must live in `crates/lumia-plugin-api`.
- Process plugins communicate with the host over newline-delimited stdio JSON-RPC with bounded line lengths, sanitized child environments, and timeouts.
- Image payloads must be passed by path plus metadata, not base64 or JSON-inline pixel buffers.
- Official bundled plugins must use the same manifest, permission, and JSON-RPC protocol as third-party plugins.

## Module Organization Rules

- Each module file must have a single clear responsibility.
- Production Rust modules (`crates/*/src/**/*.rs` and `plugins/*/src/**/*.rs`) MUST stay at or below 500 lines (mechanically enforced by `crates/lumia-app/tests/architecture.rs`).
- `lib.rs` files in library crates must contain ONLY `mod` declarations and `pub use` re-exports — no business logic.
- `main.rs` in `lumia-app` must remain a thin skeleton: `mod` declarations, `actions!` macro, and `main()` — no business logic.
- UI widget helpers belong in `widgets.rs`; theme/layout constants belong in `palette.rs`; i18n strings belong in `i18n.rs` + `i18n/text_{en,zh}.rs`; settings persistence belongs in `persistence.rs`.

## GPUI Guidance

- Prefer stable GPUI element IDs and avoid expensive allocations or side effects in `Render::render`.
- GPUI is sourced through the single pinned `gpui-kit` (`gpui_ce_kit`) dependency in workspace `Cargo.toml` (see ADR 0008). Do NOT mix a second GPUI source.
- Keep `wgpu` in `crates/lumia-app/Cargo.toml` aligned with `gpui_ce_wgpu` and `resvg`/`usvg` in `crates/lumia-svg-thumbnail/Cargo.toml` aligned with `gpui_ce_kit` (both enforced by `architecture.rs`).
- Keep `rust-toolchain.toml` aligned with the Rust version required by the locked GPUI revision and CI workflows.
- Initialize in `bootstrap.rs` with `gpui_kit::init(cx)` before creating UI, and open windows with `gpui_kit::open_window(...)`.
- Any dependency policy change or major architectural exception must include a committed ADR under `docs/adr/`.

## Verification

Run these before handing off code:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo audit
```

## Git

- Keep commits focused and use Conventional Commits: `<type>(<scope>): <subject>`.
- Do not commit generated build artifacts.
- Do not rewrite or discard user changes unless explicitly asked.
