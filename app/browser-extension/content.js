(function () {
  if (window.__quickshotExtLoaded) return;
  window.__quickshotExtLoaded = true;

  let bridge;
  let connected = false;

  // Floating non-intrusive status chip in bottom-right corner
  const chip = document.createElement("div");
  chip.style.cssText = [
    "position:fixed",
    "right:18px",
    "bottom:18px",
    "z-index:2147483646",
    "display:flex",
    "align-items:center",
    "gap:8px",
    "padding:7px 11px",
    "border-radius:999px",
    "background:#171b22fa",
    "border:1px solid #444d59",
    "color:#e6eef8",
    "font:12px/1.2 Segoe UI,system-ui,sans-serif",
    "box-shadow:0 8px 24px rgba(0,0,0,0.45)",
    "cursor:move",
    "user-select:none",
  ].join(";");

  const dot = document.createElement("span");
  dot.style.cssText = "width:8px;height:8px;border-radius:50%;background:#64748b;flex-shrink:0";
  const label = document.createElement("span");
  label.textContent = "QuickShot · Pair in extension";

  const uiBtn = document.createElement("button");
  uiBtn.textContent = "UI Tree";
  uiBtn.style.cssText =
    "background:#242b35;color:#b8c8ff;border:1px solid #566476;border-radius:999px;padding:3px 8px;font-size:11px;cursor:pointer";
  uiBtn.title = "Copy current Windows UI Automation tree to clipboard for Gemini";

  const stopBtn = document.createElement("button");
  stopBtn.textContent = "Stop";
  stopBtn.style.cssText =
    "background:#3d1722;color:#fca5a5;border:1px solid #ef4444;border-radius:999px;padding:3px 8px;font-size:11px;cursor:pointer";

  chip.append(dot, label, uiBtn, stopBtn);
  document.documentElement.appendChild(chip);

  // Dragging support
  let dragging = false, offX = 0, offY = 0;
  chip.addEventListener("mousedown", (e) => {
    if (e.target.tagName === "BUTTON") return;
    dragging = true;
    const r = chip.getBoundingClientRect();
    offX = e.clientX - r.left;
    offY = e.clientY - r.top;
  });
  window.addEventListener("mousemove", (e) => {
    if (!dragging) return;
    chip.style.left = Math.max(8, e.clientX - offX) + "px";
    chip.style.top = Math.max(8, e.clientY - offY) + "px";
    chip.style.right = "auto";
    chip.style.bottom = "auto";
  });
  window.addEventListener("mouseup", () => { dragging = false; });

  function setStatus(ok, text) {
    connected = ok;
    dot.style.background = ok ? "#49d88b" : "#f87171";
    label.textContent = text;
  }

  chrome.runtime.onMessage.addListener((message, sender, respond) => {
    if (sender.id !== chrome.runtime.id) return;
    if (message.type === "pair" && /^[0-9a-f]{64}$/.test(message.token)) {
      bridge?.close();
      setStatus(false, "QuickShot · Connecting…");
      bridge = quickShotConnect(message.token, setStatus);
    }
    respond({text: label.textContent});
  });

  uiBtn.addEventListener("click", async event => {
    if (!event.isTrusted || !bridge) return;
    try {
      const snapshot = await bridge.uiTree();
      if (!snapshot.formatted) throw Error();
      await navigator.clipboard.writeText(snapshot.formatted);
      label.textContent = "Copied " + snapshot.elements.length + " controls";
      setTimeout(() => setStatus(connected, connected ? "QuickShot Live" : "QuickShot offline"), 2000);
    } catch {
      label.textContent = "Check QuickShot pairing";
    }
  });
  stopBtn.addEventListener("click", event => {
    if (event.isTrusted) bridge?.stop();
  });
})();
