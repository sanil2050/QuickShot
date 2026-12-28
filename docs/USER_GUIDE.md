# QuickShot v1.1 User Guide

This guide walks through installing, configuring, and using QuickShot safely across native Windows apps, browsers, Excel, Paint, Blender, and custom-rendered creative or CAD suites.

## 1. Installation & First Launch

### Option A: Windows Installer (Recommended)

1. Download `QuickShot-1.1.0-Setup.exe` from [GitHub Releases](https://github.com/sanil2050/QuickShot/releases).
2. Close any running instance of QuickShot.
3. Run the installer. It installs per-user under `%LOCALAPPDATA%\Programs\QuickShot` and does **not** require administrator privileges.
4. Optional extensions (`browser-extension`, `site-extension`), `blender-addon/quickshot_scene.py`, and offline documentation (`docs\*.md`) are bundled right inside the installation folder.

### Option B: Portable ZIP

1. Download the portable x64 ZIP from [GitHub Releases](https://github.com/sanil2050/QuickShot/releases).
2. Extract the entire archive to a permanent folder and run `QuickShot.exe`.

> **Note**: Both installer and portable builds share `%APPDATA%\QuickShot\config.json` and `%LOCALAPPDATA%\QuickShot\Brain`. Windows builds are currently unsigned; if Windows SmartScreen prompts on first launch, inspect the published `SHA256SUMS.txt` before proceeding.

## 2. Control Modes & HUD Layout

QuickShot starts in **Guide Only** mode by default so you can explore without unexpected OS input:

| Mode | What QuickShot Can Do | Best For |
| --- | --- | --- |
| **Guide Only** | Draws translucent circles, boxes, arrows, and handwritten `guide_note` overlays; inspects UI trees; proposes steps in Brain without sending clicks or keystrokes. | Learning unfamiliar apps, verifying UI detection, getting step-by-step on-screen guidance. |
| **Act + Guardrails** | Executes bounded clicks, typing, scrolling, and multi-step plans on the focused foreground window while enforcing risk gates, approval prompts, Double-Esc, and mouse handoff. | Hands-free navigation, repetitive UI flows, Excel tables, multi-step visual tasks. |

- **Mini Pill vs. Full HUD**: Collapse QuickShot into the compact Mini Pill while working. Whenever a step requires manual review or approval, QuickShot automatically expands to the relevant tab.
- **Speed Modes**: Choose between smooth/balanced pointer gliding or faster pacing in Settings.

## 3. Setting Up Gemini Live & Brain Planner

All cloud AI connections are optional and configured inside the running app UI. API keys are encrypted locally using Windows DPAPI (never stored in plaintext config files).

### Gemini Live (Voice + Real-Time Vision)

1. Open the **Live** / **Settings** tab in QuickShot.
2. Paste your Gemini API key into the app and save.
3. Press **Connect** to start a live session.
4. Hold **`F8`** (Push-to-Talk) or use live voice/text input while sharing your screen.
5. **Live Transcript Copy**: Use the **Copy** button in the Live view to copy the conversation transcript, UI tree, or Gemini system prompt to your clipboard in one click.

### Brain Planner (Multimodal Vision-Reason-Act)

QuickShot's Brain tab supports any OpenAI-compatible, Gemini, Anthropic, Ollama, or Cloudflare Workers AI endpoint:

1. Open **Brain > Connections**.
2. Either paste a `curl` POST snippet (QuickShot imports the endpoint, model, auth header type, and optional `reasoning_effort` automatically), select a **Cloudflare Workers AI** preset, or point to a local **Ollama** server (`http://127.0.0.1:11434/api/chat`).
3. Enter your API key (for cloud providers) and toggle **Planner Enabled**.
4. **Built-in Gemini Fallback**: If you already entered a Gemini API key for Gemini Live and leave Brain Connections unconfigured, QuickShot automatically falls back to `gemini-2.5-flash` for closed-loop multimodal planning with fresh post-action screenshots (up to 14 replans per goal).
5. **Optional Mem0 Memory**: Under **Brain > Connections**, you can optionally connect a local (`http://127.0.0.1:8888`) or cloud Mem0 instance to store redacted preferences.

## 4. Emergency Stop & Human Takeover

You remain in charge at every millisecond:

- **Double-Escape Kill Switch**: Press physical **`Esc` twice within 1 second** anywhere in Windows to cancel active actions, stop workers, and restore your normal cursor immediately.
- **Physical Mouse / Keyboard Handoff**: When physical handoff is enabled (default), touching your physical mouse or pressing a key while QuickShot is acting immediately halts automation and returns control to you.
- **Red Stop Button**: Click **Stop** on the HUD or Mini Pill at any time.

## 5. Core Workflows

### Launching & Switching Apps (English, Hindi & Hinglish)

- Try `"Open Notepad"`, `"Open Paint"`, `"Open Calculator"`, `"Open File Manager"`, or `"Focus Chrome"`.
- QuickShot automatically resolves Start Menu shortcuts, Windows App Paths, and Microsoft Store / `AppsFolder` apps without clicking Windows Search manually.
- **Multilingual Normalization**: Local routing understands Hindi (Devanagari) and Hinglish phrasing — for example, `"ओपन फाइल मैनेजर"`, `"ओपन कैपकट"`, or `"गो टू डाउनलोड्स"`.
- **Window Management**: Ask QuickShot to tile, snap, minimize, maximize, or fit windows cleanly without requiring high-risk approvals.

### Web Browsing (Chrome & Edge)

- **New Tab & Same-Tab Navigation**: QuickShot handles Chrome (`chrome://newtab/`) and Edge (`edge://newtab/`) New Tab pages cleanly when opening URLs or launching searches.
- **Search & Result Opening**: Say `"Search mechanical keyboards"` to run a search in the focused browser, then `"Open it"` to open the verified result in the same browser.
- **Price Filters**: On supported e-commerce pages, ask for price bounds (e.g., `"under 2000"`) to apply verified price filters.
- **Continuous & Slow Scrolling**: Ask QuickShot to scroll down or read through a page slowly. Continuous scrolling automatically bounds itself to **45 seconds or 160 steps** so infinite feeds never run forever.
- **Optional Browser Extensions**:
  - Load `browser-extension` in Chrome/Edge (`chrome://extensions` -> Developer mode -> Load unpacked) to pair Gemini web tabs over loopback ports `47890` / `47891`.
  - Load `site-extension` separately for opt-in DOM inspection on a specific tab.

### File Explorer

- Say `"Open Downloads"`, `"Open Documents"`, or focus an Explorer window and ask QuickShot to select or open a local file/folder by name (`explorer_nav.rs`).

### Microsoft Excel (COM Integration)

- Focus an active Excel workbook and select a blank cell.
- Ask QuickShot to populate structured data (`fill_table`) or select a specific range (`A1:D10`).
- Clearing or cutting Excel ranges always triggers an explicit approval prompt showing the exact range before any data is modified.

### Paint & On-Screen Annotations

- In **Guide Only** or **Act** mode, ask QuickShot to point out a control (`guide_circle`, `guide_box`, `guide_arrow`) or write temporary animated handwritten notes (`guide_note`) on screen.
- In Microsoft Paint, QuickShot can preview and draw structured sketches after you review the preview in the Brain tab.

### Blender Scene Bridge

1. In Blender, go to **Edit > Preferences > Add-ons > Install...** and select `blender-addon/quickshot_scene.py` from your QuickShot folder.
2. Enable the QuickShot add-on.
3. Focus Blender and issue scene commands; destructive or complex Blender operations pause for review before running.

### Custom-Rendered / Sparse-UIA Apps (CAD, Video Editors, Creative Canvases)

Apps like AutoCAD, CapCut, Krita, DaVinci Resolve, or Blender often render toolbars and viewports without full Windows UI Automation trees:

- When UIA returns sparse controls, QuickShot automatically runs **local Windows WinRT OCR** (`Media.Ocr`) on the active window, snapping target labels to detected text coordinates.
- Clicks on these surfaces use **hover-free pixel diff** (comparing a 48×48 region before and after the click) and report `Unverified` honestly so you can confirm the result.
- If a visual click hits a UIA-identifiable button underneath, QuickShot automatically promotes it to a verified UIA click.
- If a custom canvas needs text entry, QuickShot supports `OpaqueCanvas` typing on non-sensitive windows (automatically blocked on credential, security, or financial windows).

## 6. Recorded Workflows & 69 AgentNet Guides

- **Record Your Own Workflows (`Brain > Workflows`)**: Click **Record** to demonstrate a sequence of clicks or drags in an app. Recording is strictly local-only (keystrokes are never sent to remote services; only control roles/labels and manual boundaries are captured).
- **69 Bundled AgentNet Guides (`Brain > AgentNet`)**: Browse or reference 69 curated Windows desktop task guides derived from OpenCUA AgentNet (see `AGENTNET-LICENSE.txt`). Guides act strictly as starting references — QuickShot always reinspects live controls and preserves every safety guardrail.

## 7. Troubleshooting

| Symptom | Cause & Fix |
| --- | --- |
| **"Settings are read-only. Could not decrypt the key."** | `config.json` or `providers.dpapi` was copied from a different Windows user account or machine. Delete or back up the old file and re-enter your API key under the current Windows account. |
| **"OCR unavailable"** | Local WinRT OCR needs at least one Windows OCR language pack installed (**Windows Settings > Time & Language > Language & Region** — ensure your display language has Language Features / Optical Character Recognition installed). |
| **Browser extension will not pair** | Confirm nothing else occupies `127.0.0.1:47890` or `127.0.0.1:47891`, reload the unpacked extension in Chrome/Edge, and copy the current pairing token/prompt from the Live tab. |
| **Action stops with `Blocked` or `Unverified`** | Check the result line: QuickShot may have detected a focus shift, a sensitive title/button, a dead-click streak (2 misses within 32 px), or an unverified visual change. Refocus the intended window or confirm the step in the Brain tab. |
| **Cursor stayed hidden after an unexpected crash** | QuickShot's detached `--cursor-watchdog` process automatically calls `SPI_SETCURSORS` when the main process exits. If needed, pressing `Ctrl+Alt+Del` or opening **Mouse Settings** also refreshes Windows cursors immediately. |
