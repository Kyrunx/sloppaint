# Third-Party Licenses & Attribution Notice (v1.0.0)

`sloppaint` is dual-licensed under `MIT OR Apache-2.0`.

Cargo metadata audit over all **375** external dependency packages in `Cargo.lock` (single source version `1.0.0` in root `Cargo.toml`):

- **Permissive MIT / Apache-2.0 / 0BSD / Unlicense family (336 crates):** `MIT OR Apache-2.0` (173), `MIT` (74), `Apache-2.0 OR MIT` (30), `MIT/Apache-2.0` (12), `Apache-2.0` (11), `Zlib OR Apache-2.0 OR MIT` (10), `Unlicense OR MIT` (8), `MIT OR Apache-2.0 OR Zlib` (7), `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` (4), `MIT OR Zlib OR Apache-2.0` (2), `Unlicense/MIT` (2), `Apache-2.0 AND MIT` (1), `Apache-2.0/MIT` (1), `0BSD OR MIT OR Apache-2.0` (1).
- **Unicode-3.0 (20 crates):** ICU4X / Unicode property crates (`Unicode-3.0` (18), `(MIT OR Apache-2.0) AND Unicode-3.0` (2)).
- **BSD Family (9 crates):** `BSD-3-Clause OR Apache-2.0` (2), `BSD-3-Clause OR MIT OR Apache-2.0` (2), `BSD-3-Clause` (2), `BSD-2-Clause OR Apache-2.0 OR MIT` (2), `BSD-2-Clause` (1) (`tiny-skia`, `tiny-skia-path`, `arrayref`, `moxcms`, `pxfm`, `num_enum`, `num_enum_derive`, `zerocopy`, `zerocopy-derive`).
- **Zlib (4 crates):** Zlib-licensed compression/runtime crates.
- **Boost Software License 1.0 (2 crates):** `BSL-1.0` (`clipboard-win`, `error-code`).
- **ISC (1 crate):** `libloading`.
- **Dual-licensed with permissive Apache-2.0 option selected (2 crates):** `r-efi` (`MIT OR Apache-2.0 OR LGPL-2.1-or-later`), `self_cell` (`Apache-2.0 OR GPL-2.0-only`). Neither copyleft term triggers under Apache-2.0 redistribution.
- **Bundled Font Licenses (1 crate):** `epaint_default_fonts 0.38.0` (`(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0`). Full embedded default UI font notices are stored in `packaging/licenses/` and bundled into every release archive's `licenses/` directory:
  - `packaging/licenses/OFL-1.1.txt` (SIL Open Font License 1.1)
  - `packaging/licenses/UFL-1.0.txt` (Ubuntu Font Licence 1.0)
  - `packaging/licenses/LICENSE-Hack.txt` (Hack / Bitstream Vera license)
  - `packaging/licenses/LICENSE-egui-icons-MIT.txt` and `packaging/licenses/README-egui-icons.txt`
- **Bundled App Fonts (not crates):**
  - `MangoFill.otf` — Mango Fill by Raymond Larabie (TYPO), **CC0-1.0** (public domain; rights waived). Used as the sloppaint brand display font (wordmark & headings). Notices: `crates/app_shell/src/fonts/LICENSE-Mango.txt` and `crates/app_shell/src/fonts/LICENSE-Mango-original.txt`.
  - `DejaVuSans.ttf` — DejaVu Sans (Bitstream Vera Fonts Copyright + public-domain-derived), permissive DejaVu license. Used for the text-tool glyph rasterizer. Verbatim notice: `crates/app_shell/src/fonts/LICENSE-DejaVu.txt` (bundled in `licenses/`).

No restrictive GPL-only or AGPL-only runtime dependencies are linked into `sloppaint`.
