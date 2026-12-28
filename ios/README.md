# iOS / iPadOS Shell (`xtool` + SwiftPM / SweetPad)

Thin SwiftPM wrapper around [`app_shell`](../crates/app_shell) calling `sloppaint_ios_main()` (backed by `winit` + `wgpu` Metal and built-in Apple Pencil pressure/tilt support).

## Linux (`xtool`) Workflow
1. Install `xtool` (https://xtool.sh) and provision the Darwin SDK from an Apple Developer Xcode `.xip`:
   ```bash
   xtool setup /path/to/Xcode.xip
   ```
2. Build `libapp_shell.a`, package `Frameworks/AppShellFFI.xcframework`, and create/deploy the `.ipa`:
   ```bash
   # Build .xcframework + .ipa:
   ./scripts/build_ios_ipa.sh

   # Build, sign, and deploy over USB (usbmuxd) to a connected iPad/iPhone:
   ./scripts/build_ios_ipa.sh --dev
   ```

## macOS (Xcode / SweetPad) Workflow
1. Stage `Frameworks/AppShellFFI.xcframework` (device + Simulator slices):
   ```bash
   ./scripts/build_ios_ipa.sh --xcframework-only --with-sim
   ```
2. Open `ios/Package.swift` in Xcode or generate an Xcode wrapper pointing at `Frameworks/AppShellFFI.xcframework`, then build/run from Xcode or **SweetPad** inside VS Code/Cursor.

> **Prebuilt binaries are not committed:** `ios/Frameworks/AppShellFFI.xcframework/` is git-ignored. Generate both device and Simulator slices locally via `./scripts/build_ios_ipa.sh --xcframework-only --with-sim`, and attach release `.ipa` / `.xcframework` archives to GitHub Releases instead of committing them to Git.
