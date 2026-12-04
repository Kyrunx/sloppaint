# AGENTS.md — Cross-Platform Rust Art Studio

## 1. Execution Rhythm & Token Efficiency (Qwen4-35B-A3B)
- **Cap internal reasoning:** Keep `<think>` blocks strictly under 350 words per turn. Never mentally simulate the Rust borrow checker or type system—write the crate code and let `cargo check` and `rust-analyzer` give you exact diagnostics.
- **Batch at the crate level:** Implement an entire cohesive module or single-crate feature (e.g., all structs, traits, and unit tests for one crate) in a single pass BEFORE running `cargo test -p <crate>`. Avoid 1-file-at-a-time micro-loops unless fixing a specific compiler error.
- **Minimize round-trips:** Combine related file writes in one turn, then run ONE combined verification command (e.g., `cargo check --workspace && cargo test -p <crate>`).
- **Concise status replies:** Report only changed files, test pass/fail counts, and blockers. Skip narrative recaps of code you just wrote.

## 2. Workspace Architecture & Crate Boundaries
- **Pure logic crates (`paint_core`, `paint_pigment`, `brush_io`, `tools_engine`, `layer_psd`, `anim_timeline`, `rulers_3d`):** MUST NOT depend on `wgpu`, `winit`, or UI frameworks. Keep them pure Rust (`glam`, `bytemuck`, `thiserror`) so unit tests run headlessly in milliseconds.
- **Shell crate (`app_shell`):** Owns `wgpu`, `winit`, OS stylus/touch bindings, and shaders (`crates/app_shell/shaders/*.wgsl`).
- **One target crate per task:** Do not modify unrelated crates unless updating a shared trait signature explicitly requested in the prompt.

## 3. Code & Shader Standards
- **Zero guessed APIs:** Verify `wgpu`, `winit`, and third-party crate signatures via `rust-analyzer`, Context7 MCP, or `cargo doc` before writing code.
- **Error handling:** Never use `.unwrap()`, `.expect()`, or `panic!()` in library code or file parsers (`.abr`, `.sut`, `.psd`, `.obj`, `.fbx`). Return typed `thiserror` errors. (Allowed inside `#[cfg(test)]` only.)
- **WGSL validation:** Keep all shaders in `shaders/` and validate with `naga` CLI when available before running GPU tests.
- **Testing:** Every new feature or bugfix MUST include unit tests (or headless offscreen GPU tests) in the same batch.

## 4. Verification & 3-Strike Recovery
- **Command order:** Run `cargo test -p <active_crate>` while iterating; run `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` only at phase completion gates.
- **Never destroy uncommitted work:** Never run `git reset --hard` or `git checkout -- .`.
- **3-Strike Rule:** If the same compiler or test error persists after 3 targeted fix attempts, STOP, print the exact error log and what you tried, and wait for user direction.
