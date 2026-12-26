// Run with node --test browser-extension/bridge.test.cjs. No browser or desktop actions.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const path = require("node:path");
const source = name => fs.readFileSync(path.join(__dirname, name + ".js"), "utf8");
const token = "b".repeat(64);
function tab(origin = "https://gemini.google.com") {
  const markers = new Set(), responses = [], sockets = [], posts = [], sent = [];
  const root = {
    hasAttribute: key => markers.has(key),
    removeAttribute: key => markers.delete(key),
    setAttribute: key => markers.add(key)
  };
  let tick, observe;
  const window = {};
  window.top = window;
  const ctx = vm.createContext({
    location: {origin}, window,
    document: {
      documentElement: root, body: {},
      querySelectorAll(selector) {
        assert.match(selector, /model-response/);
        return responses;
      }
    },
    MutationObserver: class {
      constructor(callback) { observe = callback; }
      observe() {}
      disconnect() {}
    },
    WebSocket: class {
      constructor(url) { assert.equal(url, "ws://127.0.0.1:47890"); sockets.push(this); }
      send(text) { sent.push(JSON.parse(text)); }
      close() {}
    },
    fetch: async (url, init) => {
      posts.push({url, init});
      return {ok:true, json:async () => ({ok:true})};
    },
    setTimeout(fn) { tick = fn; return 1; }, clearTimeout() {}
  });
  vm.runInContext(source("bridge"), ctx);
  return {
    ctx, sent, responses, sockets, posts,
    pair() { return ctx.quickShotConnect(token, () => {}); },
    scan() { observe(); tick(); }
  };
}

test("auth first, then only new, complete assistant actions, in order", () => {
  const t = tab();
  const old = '[QUICKSHOT:{"action":"stop"}]';
  const tag = '[QUICKSHOT:{"action":"clear_overlay"}]';
  const batch = '[QUICKSHOT:{"action":"batch_actions","actions":[{"action":"click_target","name":"Search"},{"action":"type_text","text":"}]"}]}]';
  const response = {innerText: old, closest: () => false};
  t.responses.push(response, {innerText: "", closest: () => true});
  t.pair();
  assert.equal(t.pair(), undefined);
  const [ws] = t.sockets;
  ws.readyState = 1;
  ws.onopen();
  assert.deepEqual(t.sent, [{type:"auth",token}]);
  ws.onmessage({data:'{"type":"hello","control_mode":"Guide only"}'});
  response.innerText = old + tag.slice(0, -1);
  t.responses[1].innerText = '[QUICKSHOT:{"action":"inspect_ui"}]';
  t.scan();
  assert.equal(t.sent.length, 1);
  response.innerText = old + tag + batch;
  t.scan();
  t.scan();
  assert.deepEqual(t.sent.slice(1), [{raw_text:tag + "\n" + batch}]);
  assert.equal(t.posts.length, 0);
});

test("foreign origins have no connection, expired pairings can be replaced", () => {
  const foreign = tab("https://gemini.google.com.example.org");
  assert.equal(foreign.pair(), undefined);
  assert.equal(foreign.sockets.length, 0);
  const t = tab("https://aistudio.google.com");
  const old = t.pair();
  t.sockets[0].onclose({code:1008});
  old.stop();
  assert.equal(t.posts.length, 0);
  const active = t.pair();
  old.close();
  assert.equal(t.pair(), undefined);
  active.stop();
  assert.equal(t.posts.length, 1);
  assert.equal(t.posts[0].url, "http://127.0.0.1:47891/action");
  assert.equal(t.posts[0].init.headers.Authorization, "Bearer " + token);
  assert.deepEqual(JSON.parse(t.posts[0].init.body), {type:"stop"});
});

test("popup extracts just the credential, clears input and only addresses the active top frame", async () => {
  const messages = [];
  let click;
  const field = {value:"invalid"};
  const elements = {st:{},snippet:field,pair:{addEventListener(_, fn){click=fn;}}};
  const context = vm.createContext({
    document:{getElementById:id=>elements[id]},setTimeout(){},
    chrome:{tabs:{query:async () => [{id:22}],sendMessage:async (id, msg, options) => {
      messages.push([id, msg.type, msg.token, options.frameId]);
      return {text:"Connected"};
    }}}
  });
  vm.runInContext(source("popup"),context);
  await click();
  assert.equal(field.value,"");
  assert.equal(messages.some(m=>m[1]==="pair"),false);
  field.value=source("bridge") + '\nconst quickShotToken="' + token + '";';
  await click();
  assert.equal(field.value,"");
  assert.deepEqual(messages.at(-1),[22,"pair",token,0]);
});
