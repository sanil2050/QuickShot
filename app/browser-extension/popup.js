const state = document.getElementById("st");
const snippet = document.getElementById("snippet");

async function contactTab(message) {
  try {
    const [tab] = await chrome.tabs.query({active: true, currentWindow: true});
    const reply = await chrome.tabs.sendMessage(tab.id, message, {frameId: 0});
    state.textContent = reply.text;
  } catch {
    state.textContent = "Open or refresh a Gemini or AI Studio tab first.";
  }
}

document.getElementById("pair").addEventListener("click", async () => {
  const match = snippet.value.match(/const quickShotToken="([0-9a-f]{64})";/);
  snippet.value = "";
  if (!match) {
    state.textContent = "Use Copy snippet in QuickShot, then paste it here.";
    return;
  }
  await contactTab({type: "pair", token: match[1]});
  setTimeout(() => contactTab({type: "status"}), 600);
});
contactTab({type: "status"});
