<div align="center">
  <img src="packaging/sloppaint.png" alt="sloppaint logo" width="112" height="112" />
  <h1>sloppaint</h1>
  <p><strong>Cross-platform wet-paint digital art studio written in Rust.</strong></p>
  <p>
    Kubelka-Munk spectral pigment mixing · GPU impasto relief · Custom brush studio ·<br/>
    2D animation & pure-Rust MP4 timelapse · 3D texture painting · Real-time multiplayer collab
  </p>
  <p>
    <a href="https://github.com/Kyrunx/sloppaint/releases/latest"><img src="https://img.shields.io/badge/release-v1.2.1-8e6aff?style=flat-square" alt="Release v1.2.1" /></a>
    <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20wgpu-f08c3a?style=flat-square" alt="Built with Rust and wgpu" />
    <img src="https://img.shields.io/badge/platforms-Linux%20%7C%20Windows%20%7C%20Android%20%7C%20iOS-4ea8de?style=flat-square" alt="Platforms" />
    <img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-43aa8b?style=flat-square" alt="License" />
  </p>
  <p>
    <a href="#showcase">Showcase</a> ·
    <a href="#features">Features</a> ·
    <a href="#architecture">Architecture</a> ·
    <a href="#building-from-source">Building</a> ·
    <a href="#keyboard-shortcuts">Shortcuts</a> ·
    <a href="#multiplayer-collab-server">Collab Server</a> ·
    <a href="#license">License</a>
  </p>
</div>

---

## Showcase

| Kubelka-Munk Wet Mixing & Impasto Lighting | 3D Texture Painting & Reference Mannequin |
| :---: | :---: |
| ![Kubelka-Munk wet mixing and impasto lighting](docs/media/wet-paint-impasto.png) | ![3D texture painting and reference mannequin](docs/media/3d-texture-painting.png) |
| *8-band spectral pigment mixing with real-time directional impasto relief* | *Paint directly onto `.obj`/`.fbx` meshes with FK/IK posing and AO* |

| 2D Frame Animation & Pure-Rust Timelapse | Real-Time Multiplayer Collab & Admin WebUI |
| :---: | :---: |
| ![2D frame animation and timelapse](docs/media/animation-timelapse.gif) | ![Multiplayer collab and admin WebUI](docs/media/multiplayer-collab.png) |
| *Timeline holds, onion skinning, and streaming pure-Rust MP4/GIF export* | *6-hex room codes, layer ownership, chunked sync, and authenticated admin UI* |

---

## Features

### 1. Wet Paint & Kubelka-Munk Pigment Engine
- **8-band spectral pigment mixing** (`paint_pigment`): blue + yellow naturally mix toward vivid green instead of muddy gray.
- **Physical wet-paint simulation** (`paint_core`): wetness, pigment load, brush pickup/depletion, smudge, blur, liquify, wet edges, and drying.
- **GPU height-map impasto lighting** (`canvas_compose.wgsl`): real-time directional shading over thick brush ridges **and** tiled substrate paper tooth, with an **adjustable lighting dial** (`Light Angle` `0°–360°` and `Light Pitch` `10°–85°`) in both the Brush Editor and Preferences.
- **Canvas backgrounds**: transparent checkerboard, solid color tint, or seamless tiled texture with configurable scale and surface tooth strength.

### 2. Brush Studio & Cross-App Importers
- **Multi-format brush import** (`brush_io`): Photoshop `.abr`, Clip Studio `.sut`, Procreate `.brush` / `.brushset` (plus extracted folders), and native `.slopbrush` packs.
- **Export & share**: export individual brushes or multi-brush packs back to `.slopbrush`, `.brush`, or `.brushset`.
- **Custom tip & grain textures**: load PNG/JPEG/BMP/WebP images directly into any brush tip or grain mask, with per-channel pressure curves, stylus tilt, stabilizer, HSB jitter, and live preview rendering.
- **Drawing aids & rulers** (`rulers_3d`): 1-point, 2-point, 3-point, and curvilinear perspective rulers with stroke snapping, plus horizontal/vertical/quadrant/radial symmetry.

### 3. Layers, Groups & Non-Destructive Adjustments
- **Full layer stack** (`layer_psd`): raster layers, nested groups, adjustment layers, alpha lock, visibility & ZIP export toggles, drag-and-drop reordering/grouping, Merge Down, Merge Group, and full chronological **undo/redo for structural layer ops**.
- **19 blend modes & clipping masks on layers and groups**: Normal, Multiply, Screen, Overlay, Darken, Lighten, Color Dodge, Color Burn, Linear Dodge, Linear Burn, Soft Light, Hard Light, Linear Light, Difference, Exclusion, Hue, Saturation, Color, and Luminosity — powered by a dynamic GPU scratch buffer stack supporting arbitrary group nesting and clipping *onto* or *inside* groups.
- **Adjustments & Filters** (both destructive and live non-destructive layers, CPU≡GPU parity):
  - Brightness / Contrast
  - Levels (In Black, Gamma, In White)
  - Hue / Saturation / Lightness & Rec. 709 Grayscale Desaturate
  - **Gradient Curves** with input/output luminance gradient bars, smooth 4-point draggable handles, and presets (`Linear`, `S-Curve`, `Lift`, `Deepen`, `Invert`)
- **Editable Text Tool** (`tools_engine`): kerning, greedy word wrap, alignment, letter spacing, line height, custom `.ttf`/`.otf` font loading embedded in `.slop` v2, and bundled DejaVu Sans fallback.

### 4. 2D Animation & Timelapse Mode
- **Frame/cel timeline** (`anim_timeline`): multi-frame holds, playback loop/ping-pong modes, frame tags, tinted past/future onion skinning, sprite sheet packing (PNG + manifest), PNG sequence export, and `.aseprite` import.
- **Built-in Timelapse Recorder**:
  - Automatically captures deduplicated, deflate-compressed frames on committed strokes, fills, text, transforms, undo/redo, and adjustments within bounded RAM (thinning interior frames while keeping the first and latest frames).
  - Top-bar **`● REC`** indicator, manual frame capture, configurable resolution (`480p`, `720p`, `1080p`), and FPS (`1–60`).
  - **100% pure-Rust H.264 Baseline `.mp4` export** (`avc1`/`avcC`, faststart `ftyp`→`moov`→`mdat`, streaming `mdat` write to disk, lossless `I_PCM` keyframes + `P_Skip` static-frame compression) with zero external codec dependencies. *(Tradeoff: lossless `I_PCM` files are larger than DCT-compressed H.264; re-encode with `ffmpeg -i in.mp4 -c:v libx264 -pix_fmt yuv420p out.mp4` for strict hardware decoders or small social uploads.)*
  - **Pure-Rust looping GIF89a export** with adaptive 256-color median-cut palette quantization and LZW compression.

### 5. 3D Texture Painting & Reference Mannequin
- **Paint directly on 3D meshes** (`.obj` and ASCII/binary `.fbx`) using all 2D brushes, layers, and Kubelka-Munk pigments, saved compactly as **`.3dslop` v3**.
- **Built-in artist mannequin** (`rulers_3d`): FK/IK bone posing, rotation orders + pre/post rotations, blendshapes, mesh part visibility, and auto-computed ambient occlusion (AO).
- **3D Exports**: shaded PNG renders, UV texture maps, PNG sequences, and looping turntable GIFs.

### 6. Project Launcher & Reference Board
- **Async launcher previews**: `.slop` (2D flattened over background/checkerboard) and `.3dslop` (3D shaded mesh render) thumbnails decode on a background thread with `mtime`-keyed caching and larger hover previews.
- **Reference Board (`.sloppanel`)**: infinite pan/zoom pinboard with multi-image arranging, text notes, eyedropper sampling from references, and save/load support.
- **Compact project format**: `.slop` v2 uses adaptive dry-RGBA8/wet-RGBA16F packing, empty-tile elision, deflate compression, and content-addressed asset/font deduplication.
- **Desktop & mobile UX**: dockable/floating/collapsible right panels on desktop, compact mobile drawer UI, customizable theme presets & colors, palm rejection, and 2-/3-finger touch undo/redo gestures.

### 7. Real-Time Multiplayer Collab Mode
- **6-hex room codes** with Host/Guest roles, per-artist layer ownership, room lock/kick/reassign moderation, and live remote cursor presence.
- **Chunked tile-delta sync** (`collab_proto` / `collab_server`): multi-tile strokes and fills split cleanly across bounded chunks, `MAX_OP_BYTES = 4 MiB` / `MAX_SNAPSHOT_BYTES = 64 MiB`, replay logging guarantees late-joining guests create prior peers' layers before replaying their strokes.
- **Zero-config LAN auto-discovery** via UDP beacon plus optional public tunneling.
- **Hardened RAM-only relay server** (`collab_server`) with an embedded HTML admin WebUI for live WS bind/URL rebinding, room inspection, rate-limit management, and logs.

---

## Architecture

Pure-logic crates have **zero** `wgpu`, `winit`, or UI dependencies so core painting, file formats, and codecs test headlessly in milliseconds:

| Crate | Responsibility |
| --- | --- |
| `paint_pigment` | 8-band Kubelka-Munk spectral mixer, color picker & sRGB/linear helpers |
| `paint_core` | Sparse `TileGrid`, wet paint simulation, stroke expansion/dynamics, `CanvasBackground` |
| `brush_io` | `.abr`, `.sut`, `.brush`/`.brushset`, `.slopbrush` import/export & custom tip/grain masks |
| `tools_engine` | Selection, Flood/Lasso Fill, Smudge, Blur, Liquify, Transform, Text rasterizer & `HistoryStack` |
| `layer_psd` | Layer tree, nested groups, 19 blend modes, adjustments & `.psd` import/export |
| `anim_timeline` | Timeline, onion skinning, sprite sheets, `.aseprite`, `.slop`/`.3dslop`, GIF89a & pure-Rust H.264 MP4 / Timelapse |
| `rulers_3d` | Perspective rulers, symmetry, `.obj`/`.fbx` loader, FK/IK skeleton, CPU 3D rasterizer |
| `collab_proto` | Binary wire protocol, room codes, layer ownership & compressed tile patches |
| `collab_server` | Standalone RAM-only WebSocket relay server, LAN UDP beacon & embedded admin WebUI |
| `app_shell` | `wgpu` pipelines & WGSL shaders, `winit` shell, `egui` studio UI, native/SAF dialogs, launcher previews |

---

## Building from Source

### Prerequisites
- Rust toolchain (edition 2024)
- On Linux: standard system libs for `wgpu`/`winit` (Vulkan/GL, Wayland/X11)
- Optional: `naga` CLI for standalone shader validation, `ffmpeg`/`ffprobe` for MP4 decode tests

### Desktop
```bash
cargo run --release -p app_shell --bin app_shell
```

### Tests & Verification
```bash
./scripts/validate_shaders.sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Release Packaging
```bash
# Build platform bundles into target/dist/ with verified SHA256SUMS.txt
./scripts/package_releases.sh --targets linux,windows,android,ios
```
- **Android (`arm64-v8a`, 16KB page-aligned):** `./scripts/build_android_apk.sh` (requires `cargo-ndk`, Android SDK/NDK)
- **iOS (`aarch64-apple-ios`):** `./scripts/build_ios_ipa.sh` (via `xtool` with provisioned iPhoneOS SDK)

---

## Multiplayer Collab Server

Run the standalone RAM-only relay server locally or on a LAN:
```bash
cargo run --release -p collab_server -- --bind 0.0.0.0:8443 --ui-bind 127.0.0.1:8444 --lan-beacon
```
Or launch with an automatic Cloudflare Quick Tunnel (prints and copies the `wss://` link):
```bash
./packaging/collab/start_with_cloudflare.sh
```
In **sloppaint**, open **Collab** in the top bar, leave Server blank for LAN auto-discovery (or paste the `wss://` URL), and click **Host Room** or enter a 6-hex room code to join.

---

## Keyboard Shortcuts

| Shortcut | Action |
| --- | --- |
| `B` / `E` | Brush / Eraser |
| `T` | Text Tool |
| `Ctrl+T` | Free Transform |
| `Ctrl+Z` / `Ctrl+Y` | Undo / Redo |
| `Ctrl+A` / `Delete` | Select All / Delete Selected Pixels |
| `Esc` | Cancel active session / close topmost popup or window |

*(Touch devices also support 2-finger tap Undo and 3-finger tap Redo with palm rejection.)*

---

## License

Dual-licensed under either of:
- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

Bundled fonts and third-party license notices are tracked in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) and `packaging/licenses/`.
