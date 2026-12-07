# Release Candidate Checklist (`v1.0.0`)

- [x] Workspace version bumped to `1.0.0` (`Cargo.toml`, `android/AndroidManifest.xml` `versionCode="100"`, `packaging/Info.plist`).
- [x] Reproducible release optimization profile enabled (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`).
- [x] Third-party license audit completed (`THIRD_PARTY_LICENSES.md`, `LICENSE-MIT`, `LICENSE-APACHE`).
- [x] Automated release packaging (`./scripts/package_releases.sh`) generating signed APK, Linux tarball, Windows portable ZIP, Apple `.app` bundle template, and `SHA256SUMS.txt`.
- [ ] Optional store distribution signing on target CI runners:
  - Android Play Store upload keystore (`ANDROID_KEYSTORE`, `ANDROID_KEY_PASS`, `ANDROID_KEY_ALIAS`) + `bundletool` AAB packaging.
  - macOS/iOS codesigning & notarization (`codesign`, `xcrun notarytool`) on a macOS runner.
