# Third-Party Licenses & Attribution Notice (v1.0.0)

`sloppaint` is dual-licensed under `MIT OR Apache-2.0`.

Cargo metadata audit over all **372** external dependency packages in `Cargo.lock`:

- **Permissive MIT / Apache-2.0 family (329 crates):** `MIT OR Apache-2.0` (172), `MIT` (73), `Apache-2.0 OR MIT` (30), `MIT/Apache-2.0` (12), `Apache-2.0` (11), `Zlib OR Apache-2.0 OR MIT` (10), `Unlicense OR MIT` (8), `MIT OR Apache-2.0 OR Zlib` (6), `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` (4), `MIT OR Zlib OR Apache-2.0` (2), `Unlicense/MIT` (2), `Apache-2.0 AND MIT` (1), `Apache-2.0/MIT` (1), `0BSD OR MIT OR Apache-2.0` (1).
- **Unicode-3.0 (20 crates):** ICU4X / Unicode property crates (`Unicode-3.0` (18), `(MIT OR Apache-2.0) AND Unicode-3.0` (2)).
- **BSD Family (13 crates):** `tiny-skia`, `tiny-skia-path`, `arrayref`, `moxcms`, `pxfm`, `num_enum`, `num_enum_derive`, `zerocopy`, `zerocopy-derive`.
- **Zlib (4 crates):** Zlib-licensed compression/runtime crates.
- **Boost Software License 1.0 (2 crates):** `clipboard-win`, `error-code`.
- **ISC (1 crate):** `libloading`.
- **Dual-licensed with permissive Apache-2.0 option selected (2 crates):** `r-efi` (`MIT OR Apache-2.0 OR LGPL-2.1-or-later`), `self_cell` (`Apache-2.0 OR GPL-2.0-only`). Neither copyleft term triggers under Apache-2.0 redistribution.
- **Bundled Font Licenses (1 crate):** `epaint_default_fonts 0.38.0` (`(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0`). Embedded default UI fonts retain their OFL-1.1 / Ubuntu Font License notices.
- **Bundled App Fonts (not crates):**
  - `MangoFill.otf` — Mango Fill by Raymond Larabie (TYPO), **CC0-1.0** (public domain; rights waived). Used as the sloppaint brand display font (wordmark & headings). Notice: `crates/app_shell/src/fonts/LICENSE-Mango.txt`.
  - `DejaVuSans.ttf` — DejaVu Sans (Bitstream Vera Fonts Copyright + public-domain-derived), permissive DejaVu license. Used for the text-tool glyph rasterizer. Notice: `crates/app_shell/src/fonts/LICENSE-DejaVu.txt`.

No restrictive GPL-only or AGPL-only runtime dependencies are linked into `sloppaint`.
