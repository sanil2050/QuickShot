# QuickShot v1.1 Architecture

QuickShot is a single-binary Windows desktop assistant built in Rust (`eframe` / `egui` + `tokio` + Win32 / WinRT / COM APIs). It separates **intent routing**, **multi-layer perception**, **safety enforcement**, and **verified OS execution** into isolated layers so that model suggestions never bypass hardware or window-binding invariants.

## System Architecture

### Mermaid Flowchart

```mermaid
flowchart TD
    IN["Voice / Text Command"] --> ROUTER["Local Rust Router (ui/router.rs · inference.rs)"]

    ROUTER --> T1["1. Simple / Native\nWin32 · UIA · Excel COM · Explorer · Window Fit"]
    ROUTER --> T2["2. Structured Flows\nBrain Workflows · 69 AgentNet Guides · Site / CDP / Blender Bridges"]
    ROUTER --> T3["3. Complex / Visual Tasks\nGemini Live Voice + Vision · Closed-Loop Multimodal Planner (up to 14 replans)"]

    T1 --> PERCEPT
    T2 --> PERCEPT
    T3 --> PERCEPT

    PERCEPT["Multi-Layer Perception & Grounding\nWindows UIA · Local WinRT OCR · Optional CDP / Site DOM"]
    PERCEPT --> SAFETY["Rust Safety Engine\nWindow & Snapshot Binding · Guardrails · Approvals · Double-Esc · Mouse Handoff · Cloak"]
    SAFETY --> EXEC["Verified Execution\nAnimated Frosted-Glass Pointer · Hover-Free Pixel Diff"]
    EXEC --> VALID["Result Validation\nPost-Action Screenshot · UIA / COM / DOM / Pixel Proof"]

    VALID -- "Needs next step (replan <= 14)" --> T3
```

### ASCII Reference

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

## Module Map (`app/src/`)

| Layer | Modules | Responsibility |
| --- | --- | --- |
| **Entry & Event Loop** | `main.rs`, `events.rs`, `protocol.rs`, `task_state.rs` | Process startup (including `--cursor-watchdog` mode), `ActionCommand` schema, inline `[QUICKSHOT:{...}]` parser, config persistence, and step reconciliation. |
| **HUD & Routing** | `ui.rs`, `ui/chrome.rs`, `ui/live.rs`, `ui/mini.rs`, `ui/widgets.rs`, `ui/icons.rs`, `ui/router.rs`, `ui/decisions.rs`, `inference.rs`, `price_intent.rs` | Full HUD and Mini Pill interfaces, local command routing, Hindi (Devanagari) & Hinglish normalization, approval dialogs, and routing tier selection. |
| **Dispatch & Closed-Loop Planner** | `ui/dispatch.rs`, `ui/dispatch/plans.rs`, `ui/dispatch/navigate.rs`, `ui/dispatch/dialog.rs`, `agent.rs`, `creative.rs` | Worker queue, reviewed plan execution (`StepState`, up to 14 replans), visual-to-UIA promotion, dead-click circuit breaker, transient same-PID rebinding, and owned-dialog handling. |
| **Perception & Grounding** | `a11y.rs`, `a11y/effects.rs`, `a11y/modal.rs`, `a11y/navigation.rs`, `a11y/web.rs`, `a11y/excel.rs`, `a11y/text_edit.rs`, `a11y/price.rs`, `capture.rs`, `native/blender.rs` | Dedicated STA UI Automation worker, post-action semantic state probes (`effects.rs`), owned modal discovery, GDI screen capture + region diffing, and local WinRT `Media.Ocr` (`OcrEngine`). |
| **Brain & Memory** | `brain.rs`, `brain/provider.rs`, `brain/vault.rs`, `brain/memory.rs`, `brain/workflow.rs`, `brain/agentnet.rs`, `brain/experience.rs`, `brain/discovery.rs`, `brain/routes.rs`, `brain/methods.rs`, `brain/excel.rs`, `brain/edits.rs` | Multimodal HTTP provider client (WinHTTP), DPAPI vault, redacted local markdown memory, demonstration workflow recorder, and 69 embedded OpenCUA AgentNet Windows guides. |
| **Live Voice & Bridges** | `gemini_live.rs`, `audio.rs`, `bridge.rs`, `cdp.rs`, `browser_nav.rs`, `browser_nav/site.rs`, `browser_nav/price.rs`, `browser_nav/gmail.rs` | Gemini Live WebSocket client + PCM audio capture/playback, loopback WebSocket/HTTP companion bridge (`47890`/`47891`), optional CDP DOM adapter, and browser navigation helpers. |
| **Native Automation** | `native.rs`, `native/documents.rs`, `native/documents/edits.rs`, `explorer_nav.rs`, `app_catalog.rs`, `app_search.rs` | Win32 window identity (`hwnd`, `pid`, `create_time`), Excel COM operations, File Explorer navigation, and installed application resolution (Start Menu, App Paths, AppsFolder). |
| **Safety, Execution & Overlay** | `safety.rs`, `safety/targets.rs`, `executor.rs`, `cursor_cloak.rs`, `overlay.rs`, `overlay/motion.rs`, `overlay/notes.rs`, `overlay/caption.rs`, `overlay/kit.rs`, `overlay/studio.rs` | Global `WH_KEYBOARD_LL` / `WH_MOUSE_LL` hooks, risk assessment, synthetic input injection, hover-free pixel diff, cursor cloaking + watchdog process, and `WDA_EXCLUDEFROMCAPTURE` layered overlay. |

## Closed-Loop Multimodal Vision-Reason-Act Planner

Complex, multi-step, or visual goals are coordinated by `ui/dispatch/plans.rs` and `brain.rs` / `brain/provider.rs`:

1. **Privacy Pre-Check & Context Assembly**: Before any remote request leaves the machine, `is_private_planning_text` rejects prompts containing emails, backslashes, URLs, credentials, or redacted tokens. QuickShot assembles a redacted goal, recalled app experience (`brain/experience.rs`), active window UIA/OCR snapshot, and a fresh JPEG screenshot (`capture.rs`).
2. **Provider Formatting (`brain/provider.rs`)**: `complete_with_image` formats multimodal payloads natively for:
   - **OpenAI Chat Completions** (`/chat/completions` — `image_url` data URI) and **OpenAI Responses** (`/responses` — `input_image`)
   - **Google Gemini** (`:generateContent` — `inline_data` JPEG + text parts, filtering out `thought: true` parts when extracting the final answer)
   - **Anthropic Messages** (`/messages` — base64 `image` content block with `anthropic-version: 2023-06-01`)
   - **Ollama** (`/api/chat` and `/api/generate` — `images: [base64]`)
   - **Cloudflare Workers AI** (with built-in presets and reasoning-effort guardrails)
   - **Built-in Gemini Fallback**: If no dedicated Brain endpoint is configured, `Brain::effective_planner_cfg()` automatically falls back to the user's configured Gemini API key using `gemini-2.5-flash:generateContent`.
   - **Automatic Text-Only Fallback**: If a configured provider rejects images with HTTP `400`, `415`, or `422`, `complete_with_image` retries once as text-only.
3. **Proposal Validation & Step State Machine**: Plans are never blind input queues. Each proposal is parsed via `inference::parse_plan_proposal`, validated against known snapshot IDs, and tracked through `StepState` (`Ready`, `Running`, `Review`, `ConfirmResult`, `Blocked`). High-risk steps (`step_requires_manual_gate`) always expand the HUD and wait for explicit user approval.
4. **Adaptive Replanning (`MAX_REPLANS = 14`)**: After a step finishes cleanly, QuickShot captures a fresh post-action screenshot and refreshed UIA/OCR observation, detects no-progress read-only loops (`is_no_progress_replan`), and requests the next step up to 14 replans until the goal completes or the user intervenes.

## Multi-Layer Perception & Grounding Hierarchy

QuickShot grounds UI targets from highest semantic fidelity to lowest, refusing to guess when safer metadata is available:

1. **Windows UI Automation (UIA)** (`a11y.rs`, `a11y/effects.rs`): Dedicated STA thread queries control trees, exact bounding boxes, `Toggle` / `ExpandCollapse` / `SelectionItem` / `Scroll` / `RangeValue` / `Transform2` / `Text` patterns, and builds `uia:` snapshot IDs. When a model emits a coordinate `VisualClick` that lands on an identifiable UIA control, `ui/dispatch.rs` automatically promotes it to a verified UIA interaction.
2. **Optional Browser DOM / CDP** (`cdp.rs`, `site-extension`): When explicitly paired for a tab, exposes structured DOM node IDs (`dom:` snapshots) and live attribute checks (`checked`, `pressed`, `expanded`, `selected`, `aria-*`).
3. **Local WinRT OCR** (`native/blender.rs`, `windows::Media::Ocr::OcrEngine`): When UIA exposes sparse or custom-rendered controls (such as Blender, CAD tools, video editors, or custom canvases), QuickShot runs Windows' on-device OCR engine using user profile languages, snaps coordinates to matched text labels, and wraps results in `<untrusted_ocr_controls>`.
4. **Hover-Free Pixel Diff** (`executor.rs`, `capture.rs`): For non-UIA visual clicks, QuickShot captures a 48×48 BGRA region immediately before clicking (after pointer settle) and again 300 ms after release to report pixel delta without fabricating semantic verification.

## Local IPC Architecture

QuickShot's browser companion bridge (`bridge.rs`) binds strictly to loopback (`127.0.0.1`):

- **WebSocket Server (`127.0.0.1:47890`)**: Accepts connections only at path `/`, with a single `Host: 127.0.0.1:47890` header and a single `Origin` matching `https://gemini.google.com`, `https://aistudio.google.com`, or `http://127.0.0.1:47891`. Every client must authenticate first with a 32-byte CSPRNG per-session hex token (`{"type":"auth","token":"..."}`).
- **HTTP Status & Bridge Endpoint (`127.0.0.1:47891`)**: Enforces `Host: 127.0.0.1:47891` and a 64 KiB body cap (`MAX_BODY = 65536`), serving pairing/status information and receiving structured extension messages.
- **Outbound Provider Calls (`brain/provider.rs`)**: Executed via native Windows WinHTTP with `WINHTTP_ACCESS_TYPE_NO_PROXY`, `WINHTTP_OPTION_REDIRECT_POLICY_NEVER`, a 512 KiB response cap, and strict scheme enforcement (HTTPS only, or HTTP restricted strictly to `localhost`, `127.0.0.1`, `::1`).

## Local Storage & DPAPI Encryption

| Location | Contents | Protection |
| --- | --- | --- |
| `%APPDATA%\QuickShot\config.json` | General app settings, control/speed preferences, Gemini Live configuration, and encrypted Gemini API key. | Secret key material encrypted under the signed-in Windows user account via DPAPI (`CryptProtectData`). If decryption fails on another account/machine, QuickShot switches settings to read-only to prevent clobbering. |
| `%LOCALAPPDATA%\QuickShot\Brain\providers.dpapi` | Brain planner provider URL, model, auth scheme, API key, alternate provider, and optional Mem0 credentials. | Entire serialized record encrypted with Windows DPAPI (`brain/vault.rs`) using atomic temp-file rename; plaintext buffers and `Settings`/`Connection` keys are zeroed in memory on `Drop`. |
| `%LOCALAPPDATA%\QuickShot\Brain\workflows.*` | Locally demonstrated step-by-step workflows recorded by the user. | Stored locally under the user's Brain folder; demonstration capture runs offline and never sends keystrokes to remote models. |
| `%LOCALAPPDATA%\QuickShot\Brain\*.md` | Redacted local notes (`mistakes.md`, `successful_actions.md`, `app_knowledge.md`, `safety_rules.md`). | Automatically redacted (`memory::redact_text`); editing notes can never weaken compiled-in Rust safety guards. |
