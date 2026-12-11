# PHASE_STATE.md

- **Current Phase:** Phase D (Text Tool)
- **Current Batch:** D.1
- **Last Clean Commit:** `<short-sha>`

## Completed Foundation (Phases 0–7)
- [x] **Phases 0–7:** Workspace crates (`paint_core`, `paint_pigment`, `brush_io`, `tools_engine`, `layer_psd`, `anim_timeline`, `rulers_3d`, `app_shell`), Kubelka-Munk 8-band mixer, core tools + undo, `.abr`/`.sut`/`.psd`, timeline, perspective rulers + `.obj`/`.fbx` bone posing, and 5-platform shell.

## Active Roadmap (Phases A–D)

- [x] **Phase A: Bugfixes — Fill Undo & 3-Finger Tap Palm Rejection**
  - [x] **A.1:** Fix Fill (`LassoFill` / bucket fill) `UndoStack` before/after snapshots (including newly created tiles) and `GpuTileCache` dirty re-upload on `undo()`/`redo()` (`paint_core`, `tools_engine`, `app_shell`) + regression tests. *(BucketFill now plans before mutating (`plan_bucket_fill`/`execute_bucket_fill`) so newly allocated tiles snapshot as absent; `cancel_stroke` rolls back applied tool-session/brush pixels directly without touching history; paint_core bulk-accessor dirty invariant tested; undo/redo GPU re-upload + removal paths verified.)*
  - [x] **A.2:** Decouple `TouchGestureTracker` from single-finger stroke dabs and `palm_rejection_enabled` so 3-finger taps fire cleanly without stray dots or breaking palm rejection (`app_shell`) + unit tests. *(Per-finger `start_ms` tracking, `peak_fingers` semantics, cancel window 250 ms/20 px, 3-finger tap ==3 fingers <300 ms <24 px/finger, taps never read/mutate `palm_rejection`; 5 new tracker tests.)*

- [x] **Phase B: `.slop` Project File Compression (Near-`.psd` Size)**
  - [x] **B.1–B.3:** Compact `.slop` v2 codec (`SLOP\x02` magic + header flags) with v1 (`SLOP0001`) auto-detect on load and the v1 writer preserved as `encode_slop_project_v1` fixtures: empty-tile elision (coords kept, payload dropped, reconstructed dirty on load), adaptive dry-RGBA8/wet-RGBA16F tile packing, planar channel layout + `flate2` deflate per tile, FNV-1a-64 content-addressed asset dedup (collision-safe inline fallback). `save_slop_project` always writes v2; `load_slop_project` reads v1+v2; `app_shell` marks every restored `TileCoord` dirty on install/session-restore so `GpuTileCache` re-uploads cleanly. Tests: legacy v1 full-fidelity, v2 round-trip (empty/dry/wet/negative coords), 1024²×3-layer benchmark **88,081,024 B → 6,486 B (99.99% smaller)**, corrupt/truncation typed-error suite. Gate: `cargo fmt --check` + `clippy -D warnings` clean; `cargo test --workspace` 194 passed / 0 failed / 1 ignored. *Note: the `.slop` serializer lives in `anim_timeline/src/project.rs` + new `project_v2.rs` (it owns `SlopProject`; `layer_psd` has no project IO and stays pure) — `layer_psd` gate (14 tests) passes unchanged; existing `flate2` dep reused, no new dependencies.*

- [x] **Phase C: Custom Brush Head Textures & Base Background Texture/Fill**
  - [x] **C.1:** Runtime custom `tip_mask` & `grain_mask` texture loading and binding in `paint_dab.wgsl` (`brush_io`, `app_shell`). *(Shader binding 4/5 + `set_brush_tip`/`set_brush_grain` already existed; added `TipBitmap::from_rgba_bytes`/`from_image_bytes` (image crate, png/jpeg/bmp/webp), `ImportedBrush::set_custom_tip`/`set_custom_grain`, spec aliases `RasterMask = TipBitmap` / `UnifiedBrushPreset = ImportedBrush` (task naming mapped onto real types), Brush Editor ColorGrain/Taper "Load Tip/Grain Image…" + Reset buttons, `DialogKind::OpenBrushTipImage`/`OpenBrushGrainImage` across zenity/kdialog/PowerShell/macOS/Android SAF (kinds 18/19) + in-app browser filter, renderer decode→preset→GPU re-upload→library save. Gate: `cargo test -p brush_io` 21 passed; `cargo check --workspace --all-targets` clean.)*
  - [x] **C.2:** `CanvasBackground` (`SolidColor`, `TransparentCheckerboard`, `TiledTexture`) rendered under Layer 0 in `canvas_compose.wgsl` with optional surface tooth interaction (`paint_core`, `app_shell`). *(New `paint_core::CanvasBackground` enum (derived `Default` = checkerboard) + `layer_psd::Document.background` source-of-truth field; `fs_bg` mode branches (checkerboard byte-identical to old paper / solid `bg_tint` / tiled texture × tint, sRGB→linear) + gated paper-tooth in `fs_tile` (tooth=0 exact no-op); `CanvasUniforms` 48→96 B with explicit padding + `CanvasBgParams` (`Pod`, `#[repr(C)]`); bg texture+sampler at group-1 bindings 2/3 with 1×1 white fallback always bound (wgpu-core 30 permits unused layout bindings per entry point); texture persistence as raw sRGB RGBA through the Phase-B `AssetTable` (flate2 + FNV-1a-64 dedup + inline fallback) under v2 header flag `V2_HEADER_HAS_BACKGROUND` (flagless old v2 files decode to default checkerboard; v1 codec untouched); `self.doc.background` propagated to every `frame_docs` at load/mutation time (`propagate_background_to_frames`/`apply_canvas_background`/`apply_canvas_bg_params`); lightweight `update_canvas_bg_params` GPU push so tint/scale/tooth slider drags skip texture re-upload; UI: "Canvas Background" window (View-menu toggle, mode selectable, sRGBA tint picker, texture import dialog, tile-scale + paper-tooth sliders) + `DialogKind::OpenCanvasBgTexture` (zenity/kdialog/PowerShell/macOS/Android SAF kind 20) + in-app browser filter. Gate: `cargo fmt --all` clean; `cargo clippy --workspace --all-targets -- -D warnings` clean; `cargo test --workspace` **208 passed / 0 failed / 1 ignored** (paint_core 34 incl. 4 new background tests, anim_timeline 23 incl. v2 bg round-trip + flagless-v2 default, app_shell 62+1 incl. 2 real-GPU bg-render tests + naga WGSL validation, layer_psd 14, brush_io 21).)*

- [ ] **Phase D: Text Tool**
  - [ ] **D.1:** Pure-Rust glyph rasterizer (`fontdue` / `ab_glyph`) + `TextLayerData` metadata and `TileGrid` rasterization with `UndoStack` integration (`tools_engine`, `layer_psd`).
  - [ ] **D.2:** Text tool UI (`T` hotkey, click-to-place cursor, `WindowEvent::Ime`/`KeyEvent` input, font/size/color controls) in `app_shell`.

## Locked Contracts & Crates
- **Pure-logic crates (`paint_core`, `paint_pigment`, `brush_io`, `tools_engine`, `layer_psd`, `anim_timeline`, `rulers_3d`):** Zero `wgpu`, `winit`, or UI dependencies.
- **`app_shell`:** Owns `wgpu` pipelines, `GpuTileCache`, `winit` touch/stylus/keyboard routing, and shaders under `crates/app_shell/shaders/`.
- **Error rule:** No `.unwrap()`, `.expect()`, or `panic!()` in library/parser code (`#[cfg(test)]` only).

## Active Blockers & Next Action
- **Blockers:** None.
- **Next command / batch:** Execute **Batch D.1** (pure-Rust glyph rasterizer + `TextLayerData` metadata + `TileGrid` text rasterization with `UndoStack` integration — `tools_engine`, `layer_psd`).
- **Note:** Phase B v2 asset table (`anim_timeline/src/project_v2.rs`: `AssetTable`, FNV-1a-64, planar f16/RGBA8 helpers) is reusable infrastructure for embedded texture blobs (used by C.2 tiled background).
- **Note:** C.2 background contract locked: `CanvasBackground` in `paint_core` (modes 0=checkerboard/1=solid/2=tiled), `Document.background` is the source of truth propagated to all `frame_docs`; GPU bg texture at `canvas_compose` group-1 bindings 2/3; `.slop` v2 flag `V2_HEADER_HAS_BACKGROUND` (0x01) gates persistence.
- **Note:** Gate `cargo fmt --all` (Phase A) re-wrapped pre-existing formatting deviations workspace-wide (formatting only; clippy `-D warnings` + full test suite re-verified after).
---

## v0.92 Review Fixes (Dec 2026) — branch `fix/fbx-skinning-and-3dslop-texture-cap` → PR #1

- [x] **Fix 1:** `.3dslop` texture dims rejected outside 64..=4096 (`project_3d.rs`) — typed `AnimError::InvalidConfig` instead of the 8192 clamp that desynced from `ensure_paint_texture`.
- [x] **Fix 2:** FBX skin weights applied per mesh (cluster→geometry OO resolution, recursive Skin-nested cluster collection, top-4 influences renormalized).
- [x] **Fix 3:** Vertex dedup key includes transformed-normal bits (hard edges preserved).
- [x] **Fix 4:** Model node world transforms always baked (`apply_node_xform` heuristic removed).
- [x] **Fix 5:** Binary FBX honors `RotationOrder` (all 6 euler orders + spherical fallback) and `PostRotation` (inverted, XYZ) — verified against assimp `GetRotationMatrix` and Blender `import_fbx.py`.
- [x] **Fix 6:** ASCII FBX `LayerElementNormal` extraction (hard normals preserved; smooth recompute only when absent).
- [x] **Fix 7:** Deterministic material color — OBJ prefers first `usemtl` (was HashMap-random), FBX prefers the material OO-linked to the first mesh (was first Material node). True per-material rendering still needs per-part colors + shader work (follow-up feature).
- [x] **Fix 8:** `ensure_valid_uvs` repairs degenerate zero/non-finite UVs in authored meshes via box projection (was pinning them to the atlas origin).
- [x] **Fix 9:** `create_new_3dslop_from_mesh` panics replaced with typed status-message early returns. 8 identical dead `unreachable!()` fallbacks remain elsewhere in renderer.rs (closure/`&self` contexts need a layer_psd infallible constructor — follow-up).
- [x] **Cosmetic:** removed dead `let _ = ti;` (skeleton.rs); `ao_quality_samples` default aligned with UI options (20 = "Med"); GIF `delay_cs.max(2)` 50fps cap documented; Android SAF picker: `ensureDefaultExtension` covers `.obj`/`.sut` for the new open kinds + explicit picker cases.
- [x] **Gate:** `cargo clippy --workspace --all-targets -- -D warnings` clean; `cargo test --workspace` 176 passed / 0 failed; real Blender FBX revalidation unchanged (bounds ±3642, rest drift 0.0005, weights 4220/4220).
