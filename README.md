# QuickShot

QuickShot is a Windows desktop assistant written in Rust. Use text or voice to navigate apps, inspect controls and annotate the screen. Start in **Guide Only** to see suggestions. Switch to **Act + Guardrails** when you want QuickShot to interact with the foreground window.

## Download QuickShot V1

[Windows x64 installer](https://github.com/sanil2050/QuickShot/releases/download/v1.0.0/QuickshotV1.exe) · [Portable ZIP](https://github.com/sanil2050/QuickShot/releases/download/v1.0.0/QuickshotV1-portable-x64.zip) · [SHA-256 checksums](https://github.com/sanil2050/QuickShot/releases/download/v1.0.0/SHA256SUMS.txt)

Close any running copy before installing. The installer runs under your Windows account and does not require administrator access. For the portable version, extract the entire ZIP and run `QuickShot.exe`. Both versions use the same local settings and memory folders. The Windows builds are unsigned.

## Demo Montage

[![Watch QuickShot AI Montage on YouTube](https://img.youtube.com/vi/Wi-pAqLitR4/maxresdefault.jpg)](https://youtu.be/Wi-pAqLitR4)

**[▶ Watch on YouTube](https://youtu.be/Wi-pAqLitR4)** · [Direct MP4 copy](media/QuickShot_Pro_Montage.mp4)

## Getting started

1. Focus the application you want to use and open QuickShot. Start with a disposable document.
2. Try “Open Paint” or “Find Line in the ribbon”. In Act mode, try “Open the View menu then expand Zoom” in an app that exposes those controls.
3. Use the red Stop button or press Escape twice within one second to interrupt an action. Physical input can also interrupt control.
4. Check the result line before continuing. A verified window, link or control change only confirms the stated step. Ambiguous controls, custom canvases and dynamically changing websites can require manual help.

## Features

- **Desktop navigation** uses Windows accessibility controls, local command routing and bounded menu and tab sequences. The target is checked between steps.
- **Browser tasks** include same-tab search, price filters on supported sites, link checks and scrolling until the current page stops growing. Continuous scrolling stops after 45 seconds or 160 steps. Infinite feeds can require another request.
- **Brain** keeps local task history and reusable methods. The optional planner can propose steps for review. Its suggestions do not override action safeguards.
- **Creative tools** include handwritten screen notes, animated pointers, Paint strokes and an optional Blender scene bridge.
- **Excel** supports range selection, table writes and checks against the active workbook. Review the range before approving changes.

## Optional connections

Voice and cloud features require configuration. Only share a screen or microphone when you intend to send that content to the selected service. Keep keys in the app and out of source control.

- Configure Gemini Live in the app for voice and screen sessions.
- For the browser companion, load the included `browser-extension` folder in Chrome or Edge and pair it with QuickShot. Reload the extension and copy the current prompt when upgrading. The local bridge uses ports 47890 and 47891.
- Load `site-extension` separately for opt-in access to a selected browser tab. Remote debugging is optional.
- Install `blender-addon/quickshot_scene.py` in Blender and enable the QuickShot scene bridge for sessions that use it.

V1 reads settings from `%APPDATA%\QuickShot` and local memory from `%LOCALAPPDATA%\QuickShot\Brain`. Earlier builds may require re-entering settings. The release includes no personal history, account credentials or saved workflows.

## Build (Windows)

### Prerequisites
- Windows 10 or 11 (x64)
- Rust toolchain (`rustup` — MSVC or GNU/MinGW target)
- Optional: a Gemini API key entered directly inside the running app UI (**never commit API keys to git**)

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

Use a Windows resource compiler for the application icon and version metadata. For GNU builds use LLVM-MinGW with the self-contained linker option. Compile `packaging/QuickshotV1.iss` with Inno Setup 6 after building the release executable to create the installer in `dist`.

## License & Attribution

Licensed under the **Apache License, Version 2.0** — see [LICENSE](LICENSE) and [NOTICE](NOTICE).

You are free to use, modify, redistribute, and build upon QuickShot for **any purpose** (personal, educational, or commercial), **provided you keep the copyright and `NOTICE` attribution** giving proper credit to **Sanil Mishra (`sanil2050`)** and **QuickShot**:

```text
QuickShot by Sanil Mishra — https://github.com/sanil2050/QuickShot
```
