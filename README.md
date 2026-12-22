# QuickShot

A fast, lightweight, safety-first **Windows AI desktop agent** built in **Rust**, combining native Windows APIs, Windows UI Automation, Gemini Decision 2, and Gemini Live behind a single Rust Safety Engine.

## Demo Montage

[![Watch QuickShot AI Montage on YouTube](https://img.youtube.com/vi/Wi-pAqLitR4/maxresdefault.jpg)](https://youtu.be/Wi-pAqLitR4)

**[▶ Watch on YouTube](https://youtu.be/Wi-pAqLitR4)** · [Direct MP4 copy](media/QuickShot_Pro_Montage.mp4)

## Architecture

```text
                  QUICKSHOT
                      │
                User command
                      │
              Local Rust Router
                      │
        ┌─────────────┼─────────────┐
        │             │             │
   Simple task   Fixed choices   Complex task
        │             │             │
   Native API    Decision 2     Gemini Live
        │             │             │
        └─────────────┼─────────────┘
                      │
              Rust Safety Engine
                      │
             Verified execution
                      │
              Result validation
```

- **Local Rust Router** — dispatches simple app/folder/browser commands locally with zero cloud inference delay, constrained target selection to Decision 2, and open-ended reasoning or voice tasks to Gemini Live.
- **Rust Safety Engine** — enforces target window/control verification before execution, cancels dependent queued actions after any failure, intercepts blind close shortcuts (`Ctrl+W`, `Ctrl+F4`, `Alt+F4`) in favor of real cursor-clicked controls, and validates outcomes after every action.
- **Emergency controls** — global **Double-Esc** kill switch (`1000 ms` window), instant **physical mouse handoff** (move your mouse once to stop the AI and restore your OS cursor), and a crash-safe cursor restoration watchdog.

## Highlights

- **Floating Gradient Control Bar** — minimized stadium pill bar with a flowing 6-stop frosted gradient, transparent Sapphire Shutter Q logo, subpixel anti-aliased border, and voice mic trigger.
- **43 Animated Frosted-Glass Cursors** — non-overlapping pointer overlays (including a custom `listening.ani` animation when focus is outside the main QuickShot HUD) plus a pulsing bluish side-screen aura while AI control is active.
- **Animated App Navigation** — glides visually into File Explorer folders/search bars and clicks real browser `+` new-tab and `×` close controls.
- **Excluded From Screen Capture** — uses `WDA_EXCLUDEFROMCAPTURE` so the transparent overlay never feeds back into Gemini's view of your desktop.
- **Optional Browser Extension** — pairs `gemini.google.com` or `aistudio.google.com` directly to the local WebSocket/HTTP bridge (`app/browser-extension/`).

## Repository Layout

```text
QuickShot/
├── app/
│   ├── Cargo.toml
│   ├── Cargo.lock
│   ├── build.rs
│   ├── assets/             # App icon, logos, and Windows resource file
│   ├── browser-extension/  # Optional Chrome/Edge MV3 companion bridge
│   └── src/                # Rust source & embedded frosted-glass cursor sprites
├── media/
│   └── QuickShot_Pro_Montage.mp4
├── LICENSE                 # Apache License 2.0
├── NOTICE                  # Attribution notice
└── README.md
```

## Build (Windows)

### Prerequisites
- Windows 10 or 11 (x64)
- Rust toolchain (`rustup` — MSVC or GNU/MinGW target)
- Optional: a Gemini API key entered directly inside the running app UI (**never commit API keys to git**)

### Compile & Run
```powershell
cd app
cargo build --release
.\target\release\QuickShot.exe
```

### Tests
```powershell
cd app
cargo test
node --test browser-extension/bridge.test.cjs
```

## Browser Extension (Optional)

1. Open `chrome://extensions` or `edge://extensions` and enable **Developer mode**.
2. Click **Load unpacked** and select `app/browser-extension`.
3. Open `gemini.google.com` or `aistudio.google.com/live`, click **Copy snippet** inside QuickShot, and paste it into the extension popup to pair that tab locally (`127.0.0.1:47890` / `47891`).

## License & Attribution

Licensed under the **Apache License, Version 2.0** — see [LICENSE](LICENSE) and [NOTICE](NOTICE).

You are free to use, modify, redistribute, and build upon QuickShot for **any purpose** (personal, educational, or commercial), **provided you keep the copyright and `NOTICE` attribution** giving proper credit to **Sanil Mishra (`sanil2050`)** and **QuickShot**:

```text
QuickShot by Sanil Mishra — https://github.com/sanil2050/QuickShot
```
