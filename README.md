# QuickShot

QuickShot is a Windows desktop assistant written in Rust. Use text or voice to navigate apps, inspect controls, run multi-step visual plans, and annotate the screen. Start in **Guide Only** to see visual overlays and suggestions. Switch to **Act + Guardrails** when you want QuickShot to interact with the foreground window under hardware-backed safety controls.

## Download QuickShot v1.1.0

[Windows x64 installer (`QuickShot-1.1.0-Setup.exe`)](https://github.com/sanil2050/QuickShot/releases/download/v1.1.0/QuickShot-1.1.0-Setup.exe) · [Portable ZIP (`QuickShot-1.1.0-portable-x64.zip`)](https://github.com/sanil2050/QuickShot/releases/download/v1.1.0/QuickShot-1.1.0-portable-x64.zip) · [SHA-256 checksums (`SHA256SUMS.txt`)](https://github.com/sanil2050/QuickShot/releases/download/v1.1.0/SHA256SUMS.txt)

Close any running copy before installing. The installer runs under your Windows account (`PrivilegesRequired=lowest`) and does not require administrator access. For the portable build, extract the entire ZIP and run `QuickShot.exe`. Both versions share the same local settings (`%APPDATA%\QuickShot`) and memory (`%LOCALAPPDATA%\QuickShot\Brain`) folders. Windows builds are currently unsigned.

## Demo Montage

[![Watch QuickShot AI Montage on YouTube](https://img.youtube.com/vi/Wi-pAqLitR4/maxresdefault.jpg)](https://youtu.be/Wi-pAqLitR4)

**[▶ Watch on YouTube](https://youtu.be/Wi-pAqLitR4)** · [Direct MP4 copy](media/QuickShot_Pro_Montage.mp4)

## What's New in v1.1

- **Closed-Loop Multimodal Vision-Reason-Act Planner**: `ui/dispatch/plans.rs` and `brain/provider.rs` now send fresh post-action screenshots alongside redacted UI/OCR context across OpenAI, Gemini, Anthropic, Ollama, and Cloudflare Workers AI endpoints — with up to **14 adaptive replans** per goal and automatic built-in Gemini API key fallback via `gemini-2.5-flash` when no custom Brain provider is configured.
- **Local WinRT OCR Grounding**: Sparse-UIA and custom-rendered applications (CAD tools, Blender, video editors, and creative canvases) now fall back to on-device Windows `Media.Ocr` (`OcrEngine`), exposing `<untrusted_ocr_controls>` with label snapping and hover-free before/after pixel diff verification.
- **Smarter Window & Control Recovery**: Same-PID multi-window and floating dialog auto-rebind (blocked on browsers and protected apps), automatic promotion of visual clicks to verified UIA controls when an exact match exists, a dead-click circuit breaker that halts repeated unreactive clicks, and `OpaqueCanvas` typing with strict credential/financial window blocks.
- **Smoother Navigation & Multilingual Support**: Continuous slow scrolling, improved Edge and Chrome New Tab URL handling, Hindi (Devanagari) and Hinglish command normalization in the local router, and a one-click live transcript copy button.

## v1.1 Architecture

```text
                       +------------------------+
                       |  Voice / Text Command  |
                       +-----------+------------+
                                   |
                                   v
                       +------------------------+
                       |   Local Rust Router    |
                       +-----------+------------+
                                   |
         +-------------------------+-------------------------+
         |                         |                         |
         v                         v                         v
+-------------------+   +---------------------+   +------------------------+
| 1. Simple/Native  |   | 2. Structured Flows |   | 3. Complex/Visual      |
| Win32 / UIA       |   | Brain Workflows     |   | Gemini Live Voice +    |
| Excel COM         |   | 69 AgentNet Guides  |   | Vision · Closed-Loop   |
| Explorer          |   | Site / CDP /        |   | Multimodal Vision-     |
| Window Fit        |   | Blender Bridges     |   | Reason-Act Planner     |
|                   |   |                     |   | (up to 14 replans)     |
+---------+---------+   +----------+----------+   +-----------+------------+
          |                        |                          |
          +------------------------+--------------------------+
                                   |
                                   v
+--------------------------------------------------------------------------+
| Multi-Layer Perception & Grounding                                       |
| Windows UIA  ·  Local WinRT OCR  ·  Optional CDP / Site DOM              |
+----------------------------------+---------------------------------------+
                                   |
                                   v
+--------------------------------------------------------------------------+
| Rust Safety Engine                                                       |
| Window & Snapshot Binding · Guardrails · Approvals · Double-Esc          |
| Physical Mouse Handoff · Cursor Cloak Watchdog                           |
+----------------------------------+---------------------------------------+
                                   |
                                   v
+--------------------------------------------------------------------------+
| Verified Execution                                                       |
| Animated Frosted-Glass Pointer · Hover-Free Pixel Diff                   |
+----------------------------------+---------------------------------------+
                                   |
                                   v
+--------------------------------------------------------------------------+
| Result Validation                                                        |
| Post-Action Screenshot · UIA / COM / DOM / Pixel Proof                   |
+--------------------------------------------------------------------------+
```

## Documentation

| Guide | What It Covers |
| --- | --- |
| **[Architecture](docs/ARCHITECTURE.md)** | System diagrams (Mermaid + ASCII), `app/src/` module map, Vision-Reason-Act loop, perception hierarchy, local IPC (`127.0.0.1:47890`/`47891`), and DPAPI storage. |
| **[User Guide](docs/USER_GUIDE.md)** | Installation, Gemini Live & Brain Planner setup, Guide Only vs. Act + Guardrails, Double-Esc & mouse handoff, app/browser/Excel/Blender/canvas workflows, encrypted workflows, and troubleshooting. |
| **[Safety & Security](docs/SAFETY_AND_SECURITY.md)** | Prompt-injection defenses, window & snapshot binding, same-PID modal scoping, sensitive action guardrails, `Checked`/`Unverified`/`Blocked` states, dead-click breaker, cursor cloak watchdog, and `WDA_EXCLUDEFROMCAPTURE`. |
| **[Changelog](docs/CHANGELOG.md)** | Public release history across `v1.1.0`, `v1.0.0`, `v1.0.0-beta.2`, and `v1.0.0-beta.1`. |

## Getting Started

1. Focus the application you want to control and launch QuickShot. Start with a disposable document.
2. Try `"Open Paint"` or `"Find Line in the ribbon"`. In **Act + Guardrails** mode, try `"Open the View menu then expand Zoom"` in an app that exposes those controls, or give a multi-step goal to the Brain planner.
3. Press **Escape twice within 1 second**, click the red **Stop** button, or move your physical mouse to interrupt control immediately.
4. Read the verification status (`Checked`, `Unverified`, or `Blocked`) before continuing. Ambiguous controls, custom canvases, and rapidly changing pages may still require manual confirmation.

## Features

- **Desktop navigation**: Uses Windows UI Automation (UIA), local WinRT OCR fallback for sparse-UIA apps, local command routing (including Hindi/Devanagari and Hinglish normalization), and bounded menu/tab sequences with between-step target checks.
- **Browser workflows**: Same-tab and New Tab search (Chrome/Edge), price filters on supported stores, link redirect verification, and continuous scrolling (bounded to 45 seconds or 160 steps, with a slow-scroll option).
- **Brain & Planner**: Keeps local DPAPI-encrypted provider settings, task history, reusable demonstrated workflows, and 69 bundled AgentNet Windows guides. The multimodal planner proposes verifiable steps and adapts across up to 14 replans without overriding built-in safety guardrails.
- **Creative & 3D tools**: Handwritten animated screen notes (`guide_note`), frosted-glass animated pointers, Paint strokes, custom-canvas OCR clicking, and an optional Blender scene bridge.
- **Excel COM integration**: Range selection, structured table writes (`fill_table`), and active workbook checks with explicit approval before clearing or cutting ranges.

## Optional Connections

Voice, vision, and cloud planning features are opt-in. Only share a screen or microphone when you intend to send that content to the configured service, and keep API keys inside the app (stored with Windows DPAPI) — never in source control.

- **Gemini Live**: Enter your Gemini API key inside the app for real-time voice + screen sessions. When no separate Brain provider is configured, QuickShot can also reuse this key for multimodal planning via `gemini-2.5-flash`.
- **Browser Companion (`browser-extension`)**: Load the included `browser-extension` folder in Chrome or Edge and pair it with QuickShot. The loopback-only bridge uses `127.0.0.1:47890` (WebSocket) and `127.0.0.1:47891` (HTTP).
- **Site Access (`site-extension`)**: Load `site-extension` separately for opt-in DOM inspection on a selected browser tab. Chrome DevTools Protocol (CDP) remote debugging is optional.
- **Blender Bridge (`blender-addon/quickshot_scene.py`)**: Install and enable the add-on in Blender for scene-level automation sessions.

QuickShot stores general settings in `%APPDATA%\QuickShot\config.json` and Brain memory, workflows, and encrypted provider keys in `%LOCALAPPDATA%\QuickShot\Brain`. Releases ship with no personal history, credentials, or saved workflows.

## Build (Windows)

### Prerequisites

- Windows 10 or 11 (x64)
- Rust toolchain (`rustup` — MSVC or GNU/MinGW target)
- Optional: Inno Setup 6 (for building the installer) and Node.js (for JS bridge tests)
- Optional: a Gemini or Brain provider API key entered inside the running app UI (**never commit API keys to git**)

### Compile & Run

```powershell
cd app
cargo build --release --locked
.\target\release\QuickShot.exe
```

### Tests

```powershell
cd app
cargo test --release --locked -- --test-threads=1
node --test browser-extension/bridge.test.cjs tests/quickshot-dom.test.cjs tests/site-access.test.cjs
```

Use a Windows resource compiler for the application icon and version metadata. For GNU builds, use LLVM-MinGW with the self-contained linker option. After building the release executable, compile `packaging/QuickShot.iss` with Inno Setup 6 to generate `dist/QuickShot-1.1.0-Setup.exe`.

## License & Attribution

Licensed under the **Apache License, Version 2.0** — see [LICENSE](LICENSE) and [NOTICE](NOTICE).

You are free to use, modify, redistribute, and build upon QuickShot for **any purpose** (personal, educational, or commercial), **provided you keep the copyright and `NOTICE` attribution** giving proper credit to **Sanil Mishra (`sanil2050`)** and **QuickShot**:

```text
QuickShot by Sanil Mishra — https://github.com/sanil2050/QuickShot
```
