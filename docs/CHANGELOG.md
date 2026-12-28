# Changelog

All notable public changes to **QuickShot** are documented in this file.

## [v1.1.0] - 2026-12-28

### Added
- **Closed-Loop Multimodal Vision-Reason-Act Planner**: `ui/dispatch/plans.rs` and `brain/provider.rs` now attach fresh post-action JPEG screenshots to planning requests across OpenAI (Chat Completions & Responses), Google Gemini (`:generateContent`), Anthropic (`/messages`), Ollama (`/api/chat` & `/api/generate`), and Cloudflare Workers AI, supporting up to **14 adaptive replans** per goal with automatic text-only retry on HTTP 400/415/422.
- **Built-In Gemini Planner Fallback**: When no custom Brain provider is configured, QuickShot automatically reuses the configured Gemini API key with `gemini-2.5-flash` for multimodal planning.
- **Local WinRT OCR Grounding**: On-device Windows `Media.Ocr` (`OcrEngine`) fallback for custom-rendered and sparse-UIA applications (CAD tools, Blender, video editors, creative canvases), emitting `<untrusted_ocr_controls>` with label snapping.
- **Hover-Free Pixel Diff & Dead-Click Circuit Breaker**: Visual clicks capture a 48×48 BGRA region post-hover before pressing and 300 ms after release; repeating an unreactive click (<5% pixel change) within 32 px on the same window twice within 20 seconds trips the dead-click circuit breaker.
- **Visual-to-UIA Auto-Promotion**: Coordinate visual clicks that land on a uniquely identifiable Windows UI Automation control are automatically promoted to verified UIA actions.
- **Same-PID Multi-Window & Floating Dialog Auto-Rebind**: Seamlessly rebinds transient focus locks across secondary windows owned by the same process instance (excluding browsers and protected apps), alongside dedicated owned-dialog handling (`ui/dispatch/dialog.rs`).
- **Semantic UIA Effect Probes (`a11y/effects.rs`)**: Independent pre/post verification of `Toggle`, `ExpandCollapse`, `SelectionItem`, `Scroll`, `RangeValue`, `Transform2` (zoom), and text selection transitions.
- **OpaqueCanvas Typing**: Enables text entry on custom-rendered creative canvases while strictly blocking credential, security, and financial windows (`safety/targets.rs`).
- **Multilingual Command Normalization**: Local router normalization for Hindi (Devanagari) and Hinglish desktop commands.
- **Continuous Slow Scrolling & Live Transcript Copy**: Added slow-scroll pacing for long reading workflows and a one-click copy button for live transcripts.
- **Documentation & Updated Installer**: Added `docs/ARCHITECTURE.md`, `docs/USER_GUIDE.md`, `docs/SAFETY_AND_SECURITY.md`, and `docs/CHANGELOG.md`, bundled via `packaging/QuickShot.iss` (`QuickShot-1.1.0-Setup.exe`).

### Improved
- **Edge & Chrome New Tab URL Handling**: Improved detection and navigation on `edge://newtab/`, `chrome://newtab/`, and `chrome://new-tab-page/` tabs so searches and URLs bind cleanly.
- **Targeted Safety Filtering (`safety/targets.rs`)**: Refined word-boundary matching so ordinary window titles (e.g., `"Pinterest"`, `"Pinned tabs"`, `"Magic Eraser"`) do not trigger false positives while credential prompts, password managers, UAC, and financial surfaces remain strictly protected.
- **Zero-Warning Release Build**: Cleaned up compiler warnings and aligned all packaging metadata to `1.1.0`.

## [v1.0.0] - 2026-12-26

### Added
- **First Stable Windows Release (`QuickShot V1`)**: Per-user Inno Setup x64 installer and portable ZIP with SHA-256 checksums.
- **Brain Tab & Local Memory**: DPAPI-encrypted provider vault (`providers.dpapi`), redacted markdown memory files, local demonstration workflow recorder, and 69 embedded OpenCUA AgentNet Windows guides.
- **Verified Desktop & Browser Navigation**: Bounded UIA menu/tab sequences, owned modal dialog discovery (`a11y/modal.rs`), loopback WebSocket/HTTP companion bridge (`127.0.0.1:47890`/`47891`), opt-in `site-extension`, optional CDP integration, price filters, and HTTPS redirect checks.
- **Excel COM & Blender Scene Bridge**: Verified Excel range selection and `fill_table` writes, plus the optional `blender-addon/quickshot_scene.py` integration.
- **Creative Overlay Suite**: Animated frosted-glass pointers, handwritten `guide_note` overlays, Paint drawing workflow, and `WDA_EXCLUDEFROMCAPTURE` overlay hiding.

## [v1.0.0-beta.2] - 2026-12-22

### Fixed & Improved
- **Cursor Handoff & Watchdog Reliability**: Refined Double-Escape cursor handoff behavior and hardened automatic cursor restoration.
- **LLVM-MinGW Launch Fix**: Fixed application launch compatibility for LLVM-MinGW self-contained Windows builds.
- **Version & Copyright Metadata**: Added Windows executable resource metadata and copyright attribution for Sanil Mishra (`sanil2050`).

## [v1.0.0-beta.1] - 2026-12-22

### Added
- Initial public beta of QuickShot for Windows x64 in Rust (`eframe`/`egui`) under Apache-2.0.
- **Guide Only** and **Act + Guardrails** operating modes with Double-Escape (1000 ms) hardware kill switch and `WH_KEYBOARD_LL` / `WH_MOUSE_LL` monitoring.
- **App Launching & Static Text Promotion**: Launch installed Windows apps via Start Menu / Windows Search resolution and promote static text clicks to actionable controls.
- Real-time **Gemini Live** voice and screen session support with Push-to-Talk (`F8`) and embedded YouTube demo montage in `README.md`.
