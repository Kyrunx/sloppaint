# AGENTS.md — Cross-Platform Rust Art Studio

## 1. Execution Rhythm & Token Efficiency (Qwen4-35B-A3B)
- **Read `PHASE_STATE.md` on start/compaction:** At the beginning of a session or immediately after compaction, read `PHASE_STATE.md` and run `git status --short` before editing code. Trust `git status` and `cargo test` over stale checklist items.
- **Check batch dependencies & deferred scope:** Do not reorder batches without checking the `Dependencies` in `PHASE_STATE.md`, and do not implement items under **Deferred / Decision-Required** without an explicit user decision.
- **Branch & commit rhythm:** Work on a dedicated batch branch (e.g., `audit/batch-N`). Make one commit per logical change with an imperative, capitalized subject matching repo style (e.g., `"Fix FBX rotation orders, ..."`, no conventional-commit prefix).
- **Update `PHASE_STATE.md` only at batch/phase gates:** When a batch or phase passes its verification command, update `PHASE_STATE.md` in a single quick edit (checkboxes, current batch/phase, and any newly locked public type/shader names or blockers). Keep it concise—never write long narrative logs into it.
- **Cap internal reasoning:** Keep `<think>` blocks strictly under 350 words per turn. Never mentally simulate the Rust borrow checker or type system—write the crate code and let `cargo check` and `rust-analyzer` give you exact diagnostics.
- **Batch at the crate level:** Implement an entire cohesive module or single-crate feature (e.g., all structs, traits, and unit tests for one crate) in a single pass BEFORE running `cargo test -p <crate>`. Avoid 1-file-at-a-time micro-loops unless fixing a specific compiler error.
- **Minimize round-trips:** Combine related file writes in one turn, then run ONE combined verification command (e.g., `cargo check --workspace && cargo test -p <crate>`).
- **Concise status replies:** Report only changed files, test pass/fail counts, blockers, and (when touching mobile/platform paths) which fixes were runtime-verified vs source-verified. Skip narrative recaps of code you just wrote.

## 2. Workspace Architecture & Crate Boundaries
- **Pure logic crates (`paint_core`, `paint_pigment`, `brush_io`, `tools_engine`, `layer_psd`, `anim_timeline`, `rulers_3d`):** MUST NOT depend on `wgpu`, `winit`, or UI frameworks. Keep them pure Rust (`glam`, `bytemuck`, `thiserror`) so unit tests run headlessly in milliseconds.
- **Shell crate (`app_shell`):** Owns `wgpu`, `winit`, OS stylus/touch bindings, GPU tile synchronization (`GpuTileCache`), and shaders (`crates/app_shell/shaders/*.wgsl`).
- **Scoped crate changes:** Only modify the crates and platform/packaging directories (`android/`, `ios/`, `scripts/`, `packaging/`) required by the active batch, plus shared trait/signature updates explicitly part of that batch's scope.

## 3. Code, Shader & Format Standards
- **Zero guessed APIs:** Verify `wgpu`, `winit`, and third-party crate signatures via `rust-analyzer`, Context7 MCP, or `cargo doc` before writing code.
- **Error handling:** Never use `.unwrap()`, `.expect()`, `panic!()`, or `unreachable!()` in library/shell code, file parsers/serializers (`.slop`, `.abr`, `.sut`, `.psd`, `.obj`, `.fbx`), or font rasterizers—use typed `thiserror` errors or infallible constructors. (Allowed inside `#[cfg(test)]` only.)
- **CPU/GPU & Undo invariants:** Every mutating tool (Brush, Eraser, Smudge, Blur, Liquify, Fill, Text) MUST record `UndoStack` before/after snapshots (including newly allocated tiles) and mark restored `TileCoord`s `dirty = true` so `GpuTileCache` re-uploads them on `undo()`/`redo()`. Once introduced (Batch 2+), use `TileGrid` lifecycle operations rather than raw `HashMap` mutations, and never push an undo entry if GPU tile readback fails (Batch 3+).
- **WGSL validation:** Keep all shaders in `crates/app_shell/shaders/` and validate with `naga` CLI (and the GPU-free validation script once added in Batch 11) before running GPU tests.
- **Testing & platform checks:** Every new feature or bugfix MUST include unit tests (or headless offscreen GPU tests) in the same batch. For non-Linux targets (`android/`, `ios/`), verify static invariants (`llvm-nm` on Mach-O archives—not GNU `nm`, guard arithmetic, Java/Rust constant parity) and note manual/runtime verification limits.

## 4. Verification & 3-Strike Recovery
- **Command order:** Iterate with `cargo test -p <active_crate>`; at every batch or phase completion gate, run `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` (audit baseline at `0233f0f`: 230 passed / 1 ignored, clippy clean).
- **Never destroy uncommitted work:** Never run `git reset --hard` or `git checkout -- .`.
- **3-Strike Rule:** If the same compiler or test error persists after 3 targeted fix attempts, update the **Active Blockers** line in `PHASE_STATE.md` with the failing crate/command and exact error, STOP, print the exact error log and what you tried, and wait for user direction.

<!-- graft:start -->
## Graft — repo context graph

This repo is indexed in `graft/`: small linked markdown nodes that explain each
system and carry exact file:line spans, kept in sync with the code through git.

For ANY task here — understanding how something works, finding where code lives,
or scoping a change — get context from the graph before grepping or opening
source files. Re-ask freely (it's cheap) and reuse literal identifiers you
already have (symbol, error string, file name) as the query. New to this repo?
Run `graft map` first — a token-budgeted orientation (dir clusters, hubs,
hotspots), no LLM, no key.

- Run `graft ask "<your question>" --source` → ranked nodes with the relevant
  code spans inlined (each hit's ≤8-line crux by default; `--full` for whole
  definitions when the crux isn't enough). Match the tool to the task shape:
  for understanding or editing, the top node IS the answer — cite its
  `covers:` file:line spans and edit straight from `--source`. For
  exhaustive tasks ("every occurrence / every caller of this pattern"), ranked
  results are top-N, not complete — run `graft grep "<literal>"` instead
  (exhaustive over indexed files, grouped by enclosing symbol), falling back
  to raw `grep -rn` only for unindexed files.
- `graft skeleton <file>` → every definition's signature + span, ~10× cheaper
  than reading the file; use it to skim an API surface.
- `graft callers <symbol>` gives precomputed, exact edges — who calls this.
  Add `--direction out` for what it calls, or `--depth N` to walk
  transitively for the full blast radius. For structural questions, skip
  ranking and use this directly.
- Or browse: `graft/INDEX.md` lists every node; follow the links.
- Monorepos and folders of multiple repos rank fairly across sub-projects —
  hits carry `[scope/]` labels naming which one they're from. Narrow with
  `graft ask "<task>" --in <scope>/` once you know where you're working.

If a returned span is truncated ("+N more lines"), open the file at that exact
range before finalizing. Only open source files when a node genuinely lacks a
needed detail, and then at the exact file:line the node points to — never
re-read whole files.

After big code changes, refresh the graph with `graft build` (deterministic,
no API key, $0).
<!-- graft:end -->
