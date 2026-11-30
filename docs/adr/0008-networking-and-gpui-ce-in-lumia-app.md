# ADR 0008: Networking in `lumia-app` and Retaining the `gpui-ce` UI Toolkit Fork

- **Status:** Accepted
- **Date:** 2026-12-01
- **Context:** Lumia audit and architectural reconciliation (`AUDIT-2026-08-29.md` H1, `AUDIT-2026-08-29-SUPPLY-CHAIN.md` S2/S10).

## Decisions

### 1. Keep scoped HTTP networking in `lumia-app` (with explicit hardening)
`lumia-app` links `http_client` (`gpui-pre-http-client`) and `reqwest_client` (`gpui-pre-reqwest-client`) for four strictly scoped, asynchronous, non-blocking features:
1. Optional GitHub release update check and Ed25519-verified installer download (`update_check.rs`), gated by `check_updates_on_startup`.
2. Optional community plugin index refresh and signed package downloads (`community_plugins.rs`), gated by `load_community_index_on_startup` (default `false`).
3. User-initiated "Open URL" image download (`viewer_actions.rs`), bounded by streaming byte caps, explicit read timeouts, and isolated per-user cache storage.

**Constraints enforced:**
- Core local image browsing, decoding, zooming, panning, rotation, metadata, and ComfyUI inspection MUST remain 100% local and never touch the network.
- Every HTTP request in `lumia-app` MUST enforce an explicit read timeout, streaming response byte limit, and HTTPS/scheme validation.
- Self-update installer downloads MUST fail closed on Ed25519 signature verification against Lumia's embedded official public key before launching any installer.
- Background startup network checks MUST be user-configurable (opt-out for updates; opt-in/default-off for the community plugin catalog).

### 2. Stay on `gpui-ce/gpui-component` (`gpui_ce_kit`), pinned by commit SHA
Lumia adopts the `gpui-ce` fork (`gpui_ce_kit`) to enable zero-readback GPU display resampling and Pixel View / Pixel Grid via `Window::gpu_context()` and `Window::paint_surface()` on `wgpu`.

**Constraints enforced:**
- `Cargo.toml` MUST pin `gpui_ce_kit` to an explicit `rev = "<40-char-sha>"` — floating git branches are forbidden.
- `crates/lumia-app/Cargo.toml`'s `wgpu` major version MUST resolve to the single `wgpu` instance used by `gpui_ce_wgpu` so `Window::gpu_context()` downcasting cannot silently break; an automated test in `crates/lumia-app/tests/architecture.rs` enforces a single `wgpu` version in `Cargo.lock`.
- `crates/lumia-svg-thumbnail/Cargo.toml` MUST stay aligned to the `resvg`/`usvg` major/minor version pulled in by `gpui-ce` (`0.48`), enforced by `architecture.rs` so duplicate copies do not enter `Cargo.lock`.
- Platforms without a shared `wgpu` context (currently Windows and macOS) MUST fall back cleanly to CPU resampling, hide GPU-only settings in UI, and bypass CPU MKS for SVGs and active animations.
- Any future upgrade of `gpui_ce_kit` must bump `gpui-pre-http-client`, `gpui-pre-reqwest-client`, `wgpu`, `resvg`/`usvg`, and `rust-toolchain.toml` together and verify all architecture tests.
