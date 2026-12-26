// Shared between the isolated extension content script and the console snippet.
function quickShotConnect(token, status) {
  if (!["https://gemini.google.com", "https://aistudio.google.com"].includes(location.origin)
      || window.top !== window || !/^[0-9a-f]{64}$/.test(token)) {
    status(false, "Pair on Gemini or AI Studio");
    return;
  }
  // A marker, never a credential, coordinates the two isolated worlds.
  const root = document.documentElement;
  const marker = "data-quickshot-watching";
  if (root.hasAttribute(marker)) {
    status(false, "Bridge already active in this tab");
    return;
  }
  root.setAttribute(marker, "");
  const base = "http://127.0.0.1:47891";
  let socket, ready = false, stopped = false, retry, scanTimer;
  const seen = new Set();

  function http(path, payload) {
    return fetch(base + path, {
      method: payload ? "POST" : "GET", redirect: "error", credentials: "omit",
      headers: {Authorization: "Bearer " + token, "Content-Type": "application/json"},
      body: payload ? JSON.stringify(payload) : undefined
    }).then(r => {
      if (stopped) throw Error();
      if (r.status === 401) { close(); status(false, "Copy a fresh snippet"); }
      if (!r.ok) throw Error();
      return r.json();
    });
  }
  function send(payload) {
    if (stopped) return;
    if (ready && socket.readyState === 1) {
      socket.send(JSON.stringify(payload));
      return;
    }
    http("/action", payload).catch(() => status(false, "QuickShot offline"));
  }
  function connect() {
    if (stopped) return;
    try {
      socket = new WebSocket("ws://127.0.0.1:47890");
      socket.onopen = () => socket.send(JSON.stringify({type: "auth", token}));
      socket.onmessage = event => {
        if (stopped) return;
        const reply = JSON.parse(event.data);
        if (reply.type === "hello") {
          ready = true;
          status(true, "QuickShot · " + reply.control_mode);
        }
      };
      socket.onclose = event => {
        if (stopped) return;
        ready = false;
        if (event.code === 1008) {
          close();
          status(false, "Copy a fresh snippet");
        } else reconnect();
      };
    } catch { reconnect(); }
  }
  function reconnect() {
    if (stopped) return;
    http("/status").then(j => {
      if (!stopped && !ready) status(true, "QuickShot · " + j.control_mode + " (HTTP)");
    }).catch(() => { if (!stopped) status(false, "QuickShot offline"); });
    retry = setTimeout(connect, 2500);
  }

  // Match only complete JSON objects, including nested batch actions and quoted delimiters.
  function* tags(text) {
    const prefix = "[QUICKSHOT:";
    for (let i = text.indexOf(prefix); i !== -1; i = text.indexOf(prefix, i + 1)) {
      const start = i + prefix.length;
      if (text[start] !== "{") continue;
      let depth = 0, quoted = false;
      for (let j = start; j < text.length && text[j] !== "\n"; j++) {
        const c = text[j];
        if (quoted && c === "\\") { j++; continue; }
        if (c === '"') quoted = !quoted;
        if (quoted) continue;
        if (c === "{") depth++;
        if (c === "}" && --depth === 0) {
          if (text[j + 1] === "]") {
            try {
              const obj = JSON.parse(text.slice(start, j + 1));
              if (typeof obj.action === "string") yield text.slice(i, j + 2);
            } catch {}
            i = j + 1;
          }
          break;
        }
      }
    }
  }
  const responses = [
    "model-response", ".model-response-text", "ms-model-response", "ms-chat-turn.model",
    "ms-chat-turn.model-turn", "ms-chat-turn .model-turn", "ms-chat-turn .model-prompt", "ms-chat-turn .model-response",
    '[data-turn-role="model"]', '[data-message-author-role="assistant"]'
  ].join(",");
  function scan(initial) {
    const fresh = [];
    for (const node of document.querySelectorAll(responses)) {
      if (node.closest('textarea,[contenteditable=true],user-query,ms-user-prompt,[data-message-author-role="user"],[data-turn-role="user"]')) continue;
      for (const tag of tags(node.innerText || "")) {
        if (seen.has(tag)) continue;
        seen.add(tag);
        if (!initial) fresh.push(tag);
      }
    }
    if (fresh.length) send({raw_text: fresh.join("\n")});
  }
  const observer = new MutationObserver(() => {
    if (scanTimer === undefined) scanTimer = setTimeout(() => {
      scanTimer = undefined;
      scan(false);
    }, 16);
  });
  function close() {
    if (stopped) return;
    stopped = true;
    clearTimeout(retry);
    clearTimeout(scanTimer);
    observer.disconnect();
    if (socket) socket.close();
    root.removeAttribute(marker);
  }
  scan(true);
  observer.observe(document.body, {childList: true, subtree: true, characterData: true});
  connect();
  return { close, stop: () => send({type: "stop"}), uiTree: () => stopped ? Promise.reject(Error()) : http("/ui-tree") };
}
