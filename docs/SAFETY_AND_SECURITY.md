# QuickShot Safety & Security Model

QuickShot treats desktop automation as a safety-critical control problem. Models — whether local or cloud-hosted — are **untrusted planners**; the Rust runtime owns every decision to focus a window, move the pointer, click, or type.

## 1. Prompt-Injection Defenses

Visible text on a screen (web pages, emails, chat apps, PDFs, terminal output, window titles, and OCR text) can contain adversarial instructions trying to hijack the assistant. QuickShot enforces three layers of isolation:

- **Untrusted Data Envelopes**:
  - Windows UI Automation trees are wrapped in `<untrusted_screen_ui_tree snapshot_id="uia:..."> ... </untrusted_screen_ui_tree>` (`a11y.rs`).
  - Local WinRT OCR detections on custom-rendered apps are wrapped in `<untrusted_ocr_controls> ... </untrusted_ocr_controls>` (`ui/dispatch.rs`).
  - Any occurrence of closing envelope tags inside window titles or element names is neutralized before formatting so screen content cannot break out of the envelope.
- **`[QUICKSHOT:` Tag Neutralization**: Across UIA (`a11y.rs`), CDP (`cdp.rs`), and native window reads (`native.rs`), any literal `[QUICKSHOT:` prefix appearing inside screen text is rewritten to `[QUICKSHOT :` so malicious web pages or documents cannot smuggle inline action tags into the bridge parser.
- **Model Echo & Hallucination Filtering**: In `gemini_live.rs`, spoken/text output transcriptions that echo raw tool JSON are dropped from the UI, and when a preceding tool call failed or remained unverified, optimistic model claims are visibly prefixed with `[Unverified/Failed]`.
- **Private Data Scrubbing**: Before sending planning goals to remote Brain providers, `plans.rs` blocks requests containing `@`, `\`, `http:`/`https:`, or sensitive keywords (`password`, `passcode`, `secret`, `credit card`, `api key`, `bearer`, `token`), and `memory::redact_text` strips secrets from local logs and Mem0 notes.

## 2. Window & Snapshot Binding

Actions are cryptographically/structurally bound to the exact OS window and UI state that was inspected:

- **`WindowIdentity` Verification**: Every bound target tracks `(hwnd, pid, create_time, process, title, window_id)`. Before and during execution (`executor.rs`, `native.rs`), QuickShot confirms the exact process instance is still alive and in the foreground.
- **Snapshot IDs (`uia:` and `dom:`)**: Planning proposals referencing a `snapshot_id` are rejected if the snapshot is unknown, stale, or points to a future step (`plans.rs`). After any action that may change the UI, the UIA cache is invalidated (`a11y::invalidate_cache()`).
- **Same-Document Guard**: `a11y/effects.rs` verifies `same_document` (matching `window_id`, `title`, and `process`) before sampling pre/post control states, preventing silent carry-over of clicks or typing across tab or document switches.

## 3. Same-PID Modal Scoping & Multi-Window Auto-Rebind

Real Windows applications frequently spawn child dialogs, inspectors, or secondary tool windows:

- **Owned Modal Discovery (`a11y/modal.rs`)**: When an action encounters a covered window or foreground shift, QuickShot inspects the new foreground window in read-only mode (never clicking or focusing during discovery). A window qualifies as an owned dialog only if:
  1. `same_instance` matches `pid`, `create_time`, and `process` (with a distinct `hwnd`).
  2. `owned_by` walks the Win32 `GW_OWNER` chain (up to 12 hops) back to the exact bound parent `hwnd`.
  3. The window class is a real dialog (`#32770`, `NUIDialog`, `bosa_sdm_XL9`, or parent disabled) — excluding popup menus and tooltips.
- **Strict Notice Dismissal (`ui/dispatch/dialog.rs`)**: Only single-button informational notices (`OK`, `Got it`, `Dismiss`, or explicitly requested `Apply`/`Later` in a non-negated user request after OS input was accepted) may be auto-dismissed in Act mode. Any choice dialog (such as `Save` / `Don't Save` / `Delete`) pauses and requires user intervention.
- **Same-PID Multi-Window Auto-Rebind**: For multi-window desktop suites (e.g., video editors or CAD palettes), QuickShot can auto-rebind transient focus locks across windows owned by the same process instance — **explicitly excluding web browsers and protected apps** so cross-tab or credential redirects are never silently rebound.

## 4. Sensitive Field & Action Guardrails

`safety.rs` and `safety/targets.rs` classify every action into `RiskLevel::Safe`, `RiskLevel::Caution`, or `RiskLevel::HighRisk`:

- **Protected Applications (`safety/targets.rs`)**: Visual clicks and custom-surface typing are unconditionally gated/blocked on Windows security and password manager processes:
  - `credentialuibroker.exe`, `consent.exe`, `logonui.exe`, `lockapp.exe`
  - `keepass.exe`, `keepassxc.exe`, `1password.exe`, `bitwarden.exe`, `lastpass.exe`
- **Protected Contexts & Sensitive Fields**:
  - Window titles or target labels referencing passwords, PINs, Windows Hello, OTP/2FA/MFA, security keys, UAC, sign-in/login, checkout, billing, credit/debit cards, CVV/CVC, or wire/bank transfers elevate actions to `HighRisk` or block them outright.
  - Password `Edit` controls and read-only fields are blocked from automated text entry (`a11y.rs`).
  - `OpaqueCanvas` typing (used for custom-rendered canvases without standard `Edit` controls) is explicitly blocked whenever `custom_text(process, title)` detects credential, security, or financial surfaces.
- **High-Risk Verbs, Hotkeys & Payloads**:
  - Destructive click labels (`delete`, `remove`, `uninstall`, `erase`, `wipe`, `purchase`, `pay`, `transfer`, `place order`, etc.) always require explicit human approval.
  - Destructive hotkeys (`Delete`, `Alt+F4`, `Win+R`, `Ctrl+Shift+W/Q`, `Ctrl+Shift+Del`), form submissions (`DomType { submit: Some(true) }`), Excel range clears/cuts, and `TypeText` pressing Enter inside terminals (`PowerShell`, `CMD`, `Terminal`), email, chat, or banking windows require manual confirmation.
  - Shell and registry tools are blocked from automatic launch in `app_catalog.rs` and `app_search.rs`.

## 5. Honest Verification States (`Checked` / `Unverified` / `Blocked`)

QuickShot distinguishes between *sending input* and *proving an outcome*:

| State | Meaning | Examples |
| --- | --- | --- |
| **`Checked`** | Independent post-action evidence confirmed the intended state change. | UIA `ToggleState`, `ExpandCollapseState`, `SelectionItem`, `ScrollPercent`, `RangeValue`, or `ZoomLevel` transitioned (`a11y/effects.rs`); Excel COM verified written range; browser URL/DOM state matched. |
| **`Unverified`** | OS input was accepted cleanly, or pixels changed, but no semantic proof exists. | `VisualClick` on a non-UIA canvas (even when pixels change, `t5_verified` remains `None`); typing into an opaque surface; unconfirmed page load. Reviewed plans pause in `ConfirmResult` when a step requires human visual confirmation. |
| **`Blocked`** | Execution was prevented by policy, risk gate, focus/window mismatch, dead-click breaker, or user denial. | High-risk approval denied or expired; foreground window changed mid-glide; protected app/field; unverified redirect wrapper. |

## 6. Hover-Free Pixel Diff & Dead-Click Circuit Breaker

- **Hover-Free Pixel Diff (`executor.rs`, `capture.rs`)**: For `VisualClick` actions on custom-rendered apps, QuickShot glides to the target, lets the cursor settle (35 ms) so hover highlights stabilize, captures a 48×48 BGRA crop *before* `MOUSEEVENTF_LEFTDOWN`, releases after 25 ms, waits 300 ms for redraw, and captures the *after* crop. Comparing crops post-hover avoids false positives caused solely by mouse-enter hover styling.
- **Dead-Click Circuit Breaker (`ui/dispatch.rs`)**: If a `VisualClick` produces unchanged pixels (or `< 5.0%` pixel change in the 48×48 region), QuickShot records the miss `(window_id, x, y, timestamp, streak)`. Once 2 consecutive misses occur within **32 pixels** on the same window inside a **20-second** window (`is_repeat_dead_visual_click`), the circuit breaker blocks further identical clicks and forces re-inspection or human guidance.

## 7. Hardware Interruption & Cursor Cloak Watchdog

QuickShot installs dedicated low-level Win32 hooks (`WH_KEYBOARD_LL` and `WH_MOUSE_LL` on thread `quickshot-safety-hooks` in `safety.rs`):

- **Synthetic vs. Physical Differentiation**: QuickShot tags every injected mouse event with the `0xB400_0000` high-byte `dwExtraInfo` prefix and every injected keyboard event with a per-process SplitMix64 random nonzero tag. Any non-injected event is recognized instantly as physical user input.
- **Double-Escape Kill Switch**: Pressing physical `Escape` twice within `1000 ms` (`DOUBLE_ESCAPE_WINDOW_MS`) immediately trips `TAKEOVER_TRIGGERED`, cancels active workers, uncloaks the OS cursor, and returns full control.
- **Physical Mouse & Keyboard Handoff**: While automation is armed, physical mouse movement/clicks or non-hotkey keyboard presses immediately trigger takeover (`"Physical mouse input — instant handoff"`), aborting in-flight input.
- **Fail-Closed Hook Monitoring**: If either low-level hook fails to install or stops, `monitor_available()` turns false and QuickShot locks into takeover state rather than running unmonitored.
- **Cursor Cloak Watchdog (`cursor_cloak.rs`)**: While QuickShot animates its frosted-glass pointer, it replaces the 14 standard Windows system cursors with transparent 32×32 handles **in session memory only** (never writing to the Windows Registry). Before cloaking is even permitted (`WATCHDOG_ALIVE`), QuickShot spawns a detached child process (`QuickShot.exe --cursor-watchdog <parent_pid>`) that blocks at 0% CPU on `WaitForSingleObject(parent_handle, INFINITE)`. Even if QuickShot crashes or is force-killed via Task Manager, the watchdog wakes immediately and calls `SystemParametersInfoW(SPI_SETCURSORS, ...)` to restore the user's normal Windows cursors.

## 8. Capture Privacy (`WDA_EXCLUDEFROMCAPTURE`) & Local IPC

- **Screen-Capture Exclusion**: QuickShot sets `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` (`0x0000_0011`) on its overlay and HUD windows (`overlay.rs`). Neither QuickShot's own screenshots nor Gemini Live screen feeds see QuickShot's pointers, annotations, or HUD chrome — preventing visual feedback loops and accidental disclosure of HUD UI.
- **Loopback-Only Companion IPC**: Ports `47890` (WebSocket) and `47891` (HTTP) listen exclusively on `127.0.0.1`, enforce strict `Host` and `Origin` allowlists (`gemini.google.com`, `aistudio.google.com`, `127.0.0.1:47891`), and require a 32-byte random per-session authentication token.
- **Encrypted Secret Storage**: API keys are stored encrypted with Windows DPAPI (`%APPDATA%\QuickShot\config.json` and `%LOCALAPPDATA%\QuickShot\Brain\providers.dpapi`) and zeroed in memory when dropped.
