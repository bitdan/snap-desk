<p align="center">
  <img src="resources/icons/128x128@2x.png" alt="Snap Desk" width="96" height="96" />
</p>

<h1 align="center">Snap Desk</h1>

<p align="center">
  A free, open-source, cross-platform screenshot and screen recording app for Windows, macOS (Apple silicon), and Linux.<br />
  Screenshots, scrolling capture, annotation, pinning and Picture in Picture, recording with an editor, OCR, translation, and clipboard history in one app.
</p>

<p align="center">
  <a href="#download">Download</a> ·
  <a href="https://bitdan.github.io/snap-desk/en/">Website</a> ·
  <a href="#features">Features</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="TECHNICAL.md">Technical Guide (Chinese)</a> ·
  <a href="Snap_Desk_TODO.md">Roadmap (Chinese)</a> ·
  <a href="docs/performance/README.md">Performance test (Chinese)</a>
</p>

<p align="center"><a href="README.md">简体中文</a> · English</p>

<p align="center">
  <a href="https://github.com/bitdan/snap-desk/releases/latest"><img src="https://img.shields.io/github/v/release/bitdan/snap-desk?logo=github&label=release" alt="Latest release" /></a>
  <a href="https://github.com/bitdan/snap-desk/releases"><img src="https://img.shields.io/github/downloads/bitdan/snap-desk/total?label=downloads" alt="Downloads" /></a>
  <img src="https://img.shields.io/badge/language-Rust-dea584?logo=rust" alt="Language: Rust" />
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-1f9ad6" alt="Platforms: Windows, macOS, Linux" />
  <a href="LICENSE"><img src="https://img.shields.io/github/license/bitdan/snap-desk" alt="License: GPL-3.0" /></a>
</p>

| Light theme | Dark theme |
| :---: | :---: |
| ![Main window capture page, light theme](docs/assets/screenshots/main-light.png) | ![Main window capture page, dark theme](docs/assets/screenshots/main-dark.png) |

Screenshots show the Simplified Chinese interface; the app also ships an English UI.

## Performance

Native Rust, no embedded browser engine. Measured on a release build; full data in the [performance test](docs/performance/README.md) (Chinese).

<p align="center"><img src="docs/assets/performance.en.svg" alt="Measured performance: 7 MB in the tray, capture overlay opens in 0.12 s, offline OCR of a screen in 0.94 s, DeepL translation in 1.59 s; memory over 13 minutes of use settles at 67 MB when idle; per-run response times" width="960" /></p>

## Features

✅ Supported. Capture, recording, pinning, and the clipboard all run on your computer; images or text are sent to a provider only when you choose an online service. See the [roadmap](Snap_Desk_TODO.md) for plans.

### Screenshot & Annotation

![Capture: a selected region with the annotation and action toolbar below](docs/assets/screenshots/annotate.png)

- ✅ Region and full-screen capture, snapping to windows and interface elements
- ✅ Freehand, polygon, and multi-window capture, transparent outside the shape
- ✅ Multiple monitors, mixed scaling, capture delay, optional cursor
- ✅ Magnifier and color picker
- ✅ Reuse last selection; copy, pin, or save right after selecting
- ✅ Type the position and size (px / dp), lock an aspect ratio, size presets; move, grow, shrink, or resize the selection symmetrically with the arrow keys
- ✅ Capture history: replay the last 20 captures with `,` / `.` and keep editing
- ✅ 16 annotation tools: rectangle, ellipse, arrow, arrow with label, line, polyline, pen, highlighter, text, numbered label, spotlight, magnifier, mosaic, blur, pixel eraser, delete annotation
- ✅ Undo/redo, collapsible and reorderable toolbar
- ✅ PNG / JPEG / WebP / PDF export with custom filenames
- ✅ Quick save (Shift+click Save or Ctrl+Shift+S), auto-save with scheduled cleanup

### Scrolling Screenshot

![Scrolling capture with the live stitching preview on the right](docs/assets/screenshots/scroll-capture.png)

- ✅ Vertical or horizontal scrolling: the first scroll inside the selection sets the direction; scroll horizontally with a touchpad or tilt wheel, or hold Shift while scrolling
- ✅ Keeps up with continuous scrolling; automatic stitching, with back-and-forth scrolling along the same axis; press Ctrl+C to finish and copy, the pin shortcut to finish and pin, or the screenshot shortcut again to crop the result first; Esc cancels
- ✅ Live preview and failure recovery
- ✅ PNG export with a white or transparent background
- ✅ Afterwards, blank ends are cropped automatically and can be adjusted; then copy, save, pin, or recognize text

### Screen Recording

![Recording: toolbar for range, audio, pointer, and input effects after selecting a region](docs/assets/screenshots/recording.png)

- ✅ Region, window, or full-display recording, MP4 / GIF
- ✅ System audio, microphone, mouse pointer
- ✅ Countdown, pause/resume
- ✅ Live annotation that fades out or is cleared by hand
- ✅ Edit after recording: auto zoom on clicks (zoom in or spotlight), draggable zoom spans, a redrawn cursor, background / padding / rounded corners / shadow, aspect ratio, motion blur, and trimming; the original recording is kept for re-exporting
- ✅ Input effects: key hints, click rings, pointer trails, drag paths, scroll hints
- ✅ Adjustable frame rate, quality, bitrate, and encoder; 120 FPS on high refresh displays

### Image Pinning

| Pinned image | Toolbar |
| :---: | :---: |
| ![A pinned image floating above a page](docs/assets/screenshots/pin.png) | ![Pin toolbar below the image: annotation, zoom, image adjustments, and recognition](docs/assets/screenshots/pin-toolbar.png) |

- ✅ Pin captures, image files, or clipboard text / rich text / colors
- ✅ Picture in Picture: a live view of a window or a screen region that follows videos and terminal output
- ✅ Always on top, zoom, opacity, lock, click-through
- ✅ Groups and shared appearance (shadow, corner radius, border)
- ✅ Rotate, flip, grayscale, invert, auto adjust
- ✅ Annotate, copy, save, drag out to other apps
- ✅ OCR, QR code / barcode recognition, image translation

### Top Shelf

![Shelf cards hanging from the top of the screen](docs/assets/screenshots/shelf.png)

- ✅ Opens with a shortcut or when the pointer rests at the top center of the screen
- ✅ Holds chosen categories: text, images, files, links, paths, colors, favorites
- ✅ Click to copy, drag to share, take down as a pinned image
- ✅ Undoable removal that leaves clipboard history untouched

### Clipboard History

| History window | Combined export |
| :---: | :---: |
| ![Clipboard history window: search, categories, and text/image cards](docs/assets/screenshots/clipboard.png) | ![Combined export: item order and long-image preview](docs/assets/screenshots/clipboard-composer.png) |

- ✅ Text, image, and file-path history
- ✅ Categories, search, favorites, previews
- ✅ Enter pastes into the previous window, `Ctrl+1`–`9` quick pick, multi-select batch actions
- ✅ Combined export to PDF / long image / separate files, with reordering and text rewriting
- ✅ Retention days, item count, and size limits

### OCR, QR Codes & Barcodes

| OCR result | QR code |
| :---: | :---: |
| ![OCR result: recognition boxes on the image beside editable text](docs/assets/screenshots/ocr.png) | ![QR code recognition result](docs/assets/screenshots/qr.png) |

- ✅ Offline: PaddleOCR PP-OCRv6, Windows OCR, Apple Vision, WeChat OCR (experimental)
- ✅ Online: OCR.space, Paddle API, Groq Vision, DeepSeek, custom vision services
- ✅ Shortcut-driven recognition, with recognition boxes over the original image
- ✅ Merge line breaks, tidy spaces, auto copy
- ✅ Local QR code and barcode recognition (Code 128, EAN, UPC and more), several codes per image, with confirmation before opening links

### Translation

| Translate after OCR | Translation window |
| :---: | :---: |
| ![Screenshot translation with the result placed over the original text](docs/assets/screenshots/translate.png) | ![Translation window: language detection, auto Chinese–English, and a DeepL result](docs/assets/screenshots/translation-window.png) |

- ✅ Online: DeepL, Microsoft Translator, Groq, DeepSeek, OpenAI, custom text services
- ✅ Local: Ollama and other compatible services
- ✅ Selected-text, screenshot, and pinned-image translation, plus a standalone window
- ✅ Screenshot translation happens in place: translations are drawn over the original text in its colors and stay editable as annotations
- ✅ Optionally let a vision-capable model read and translate the screenshot directly, without OCR
- ✅ Automatic Chinese ↔ English, plus Japanese, Korean, French, German
- ✅ Translate back, swap languages, keep on top

### AI & Service Management

![Service management: local engines and online services](docs/assets/screenshots/services.png)

- ✅ Multiple account/model connections, several keys each tested individually
- ✅ DeepSeek, Groq, OCR.space, PaddleOCR, DeepL, Microsoft Translator presets, plus Chat Completions–compatible services
- ✅ Keys stored in Windows Credential Manager / macOS Keychain / Linux Secret Service
- ✅ Local OCR models installed on demand, verified, unloaded when idle

### Updates & Settings

| Shortcuts | App updates |
| :---: | :---: |
| ![Shortcut settings](docs/assets/screenshots/shortcuts.png) | ![App update settings](docs/assets/screenshots/update.png) |

![Log page](docs/assets/screenshots/logs.png)

- ✅ Stable / beta online updates with signature verification
- ✅ Download mirror, update proxy, check interval
- ✅ Custom shortcuts, conflict detection, command-line actions
- ✅ Tray icon, launch at login
- ✅ Chinese / English UI, light / dark theme, onboarding guide
- ✅ Settings import / export
- ✅ Log filters and diagnostics export

## Download

[Download from GitHub Releases](https://github.com/bitdan/snap-desk/releases) · [Installation on the website](https://bitdan.github.io/snap-desk/en/#download)

### Install from a terminal

**Windows x64 · PowerShell**

```powershell
irm https://bitdan.github.io/snap-desk/install.ps1.txt | iex
```

**macOS Apple silicon · Linux x64**

```sh
curl -fsSL https://bitdan.github.io/snap-desk/install.sh | sh
```

On macOS this installs into `~/Applications`. On Linux this installs the AppImage at `~/.local/bin/snap-desk.AppImage`.

**Debian / Ubuntu x64 · deb**

```sh
curl -fsSL https://bitdan.github.io/snap-desk/install.sh | sh -s -- --deb
```

### Install with a package manager

**Windows x64 · Scoop**

```powershell
scoop bucket add snap-desk https://github.com/bitdan/homebrew-snap-desk
scoop install snap-desk/snap-desk
```

**Windows x64 · WinGet**

```powershell
winget install --id bitdan.SnapDesk
```

**macOS Apple silicon · Homebrew**

```sh
brew install --cask bitdan/snap-desk/snap-desk
```

AUR is pending publication.

<details>
<summary><strong>macOS and Linux notes</strong></summary>
<br />

- **macOS**: tested on an Apple silicon Mac, with the same features as the Windows version. Not notarized by Apple: on first launch, allow it in System Settings → Privacy & Security, then allow Snap Desk under Privacy & Security → Screen & System Audio Recording (called Screen Recording on macOS 14 and earlier). The app is signed with a fixed certificate, so updates keep the permission. Offline text recognition uses the built-in Apple Vision; PaddleOCR and WeChat OCR are Windows-only, so use an online service instead.
- The Linux build has only passed CI builds and automated tests and has not been tested on real hardware; please open an issue if something does not work.
- **Linux**: the AppImage (about 100 MB) bundles its dependencies and updates online; the deb (about 20 MB) is upgraded by installing the new package. On Wayland, capture is single-display, recording goes through the ScreenCast portal, pause/resume, input effects, and live annotation are X11-only, clipboard history and selected-text translation go through Xwayland, and direct paste falls back to copy only.

</details>

## Quick Start

1. Press `F1` to capture, drag a region, then annotate, copy, or save. Screenshots need no setup.
2. Pick OCR and translation engines under Recognition & Translation: install resources for offline engines, or enter your own API key for online services.
3. Default shortcuts: `F1` capture · `F2` pin · `F3` record · `Alt+V` clipboard · `Alt+T` translate · `Alt+Z` shelf · `Alt+C` OCR (letter keys use `Ctrl+Alt` on macOS).
4. If global shortcuts cannot be registered (for example on Wayland), bind a system shortcut to `snap-desk --action capture`; other actions are `pin`, `record`, `history`, `translate`, `shelf`, and `ocr`.
5. Scripting: `snap-desk capture -o shot.png` saves a screenshot to a file and `snap-desk ocr [image]` prints recognized text to stdout, both without opening any window; run `snap-desk help` for all options, or see the [FAQ (Chinese)](docs/guide/faq.md#cli).

For development, builds, and service integrations, see the [technical guide (Chinese)](TECHNICAL.md).

## FAQ

**Do OCR and translation work offline?** OCR does: PaddleOCR, Windows OCR, Apple Vision, and WeChat OCR recognize text locally. Translation uses online services, or a compatible service running on your machine such as Ollama.

**Is it free?** Yes, free and open source (GPL-3.0-only). Third-party online services may charge.

**A shortcut does nothing?** Check whether it is marked in use on the Shortcuts page and run the shortcut test; meanwhile use the tray menu or a command-line action.

**Black screenshots or “no permission” when recording on macOS?** macOS ties the Screen & System Audio Recording grant to the app's signature, so a build with a different signature invalidates the old grant even though the switch still looks on. Clear Snap Desk's old grants in Terminal, quit and reopen Snap Desk, allow access when prompted on the next capture, then restart the app once more:

```bash
tccutil reset All io.snapdesk.app
```

You can also remove Snap Desk manually under System Settings → Privacy & Security → Screen & System Audio Recording with the “−” button. The command also clears Accessibility and Input Monitoring grants; allow them again when prompted.

## Feedback

Use the [issue forms](https://github.com/bitdan/snap-desk/issues/new/choose); Chinese and English are welcome. Include the version, OS, and steps to reproduce, and remove secrets and personal data before sharing screenshots, logs, or diagnostics bundles.

## Acknowledgements

- [Tendedero](https://github.com/alejandrobujan/tendedero) by Alejandro Buján: a reference for the top shelf's hanging cards, hover-to-reveal, click-to-copy, and drag-to-share interactions. Thanks for sharing the project as open source.
- [GPUI](https://www.gpui.rs/) (by Zed): the GPU-accelerated Rust UI framework the current version is built on; earlier versions were built on [Tauri](https://github.com/tauri-apps/tauri).
- [wechat_ocr_sdk](https://github.com/MapleREHub/wechat_ocr_sdk): provides the Rust adapter for WeChat PC's built-in OCR engine.
- [LINUX DO](https://linux.do): a sincere, friendly and professional tech community; thanks to its members for trying Snap Desk and sending feedback.

## Star History

<a href="https://www.star-history.com/#bitdan/snap-desk&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=bitdan/snap-desk&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=bitdan/snap-desk&type=Date" />
    <img alt="Star history chart for Snap Desk" src="https://api.star-history.com/svg?repos=bitdan/snap-desk&type=Date" />
  </picture>
</a>

## License

[GPL-3.0-only](LICENSE)
