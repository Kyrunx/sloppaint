# Release Candidate Checklist (`v1.2.2`)

- **Versioning scheme:** Tag == crate version (`v<Cargo.toml version>`, e.g. `v1.0.0` for `1.0.0`; Android `versionCode` / iOS `CFBundleVersion` derived as `major * 100 + minor * 10 + patch` = `100`).
- [x] Single version source in root `Cargo.toml` (`[workspace.package].version = "1.0.0"`), validated against `android/AndroidManifest.xml`, `ios/Info.plist`, `THIRD_PARTY_LICENSES.md`, and this checklist.
- [x] Reproducible release optimization profile enabled (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`).
- [x] Third-party license audit completed (`THIRD_PARTY_LICENSES.md`, `LICENSE-MIT`, `LICENSE-APACHE`, `crates/app_shell/src/fonts/LICENSE-*.txt`, and `packaging/licenses/*.txt` bundled in every release archive under `licenses/`).
- [x] Automated release packaging (`./scripts/package_releases.sh`) generating Linux tarball, Windows portable ZIP (`cargo-xwin`, or fallback `SLOPPAINT_WIN_LIBS` + `lld-link`, hard-failing if missing), signed Android APK (`16KB`-aligned via `zipalign -P 16`, explicit `ANDROID_KEYSTORE` required in `--release` mode), iOS build via `./scripts/build_ios_ipa.sh` (`.ipa` or `aarch64-apple-ios` XCFramework archive; generated on demand and attached to GitHub Releases rather than committed to Git; macOS `.app` target dropped), and verified `SHA256SUMS.txt` (`sha256sum -c`).
- [ ] Optional store distribution & GitHub release upload:
  - Android Play Store upload keystore (`ANDROID_KEYSTORE`, `ANDROID_KEY_PASS`, `ANDROID_KEY_ALIAS`) + `bundletool` AAB packaging.
  - iOS `.ipa` signing & notarization via `xtool` (with provisioned iPhoneOS SDK) or Xcode on macOS.
  - Optional detached checksum signing (`--sign-gpg` / `--sign-minisign`) and GitHub release upload (`--publish` via `gh release create "v<version>"`).
