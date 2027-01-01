// Node 22. Only used by test-desktop-runtime.py with a disposable local
// WebView2 profile. Return counts and booleans, never text or session ids.
import { readFile } from "node:fs/promises";
import { setTimeout as sleep } from "node:timers/promises";

const [, , portFile, turnArg] = process.argv;
const turn = Number(turnArg);
if (!Number.isSafeInteger(turn) || turn < 1) throw Error("Invalid test turn");
const [port, browser] = (await readFile(portFile, "utf8")).trim().split(/\r?\n/);
if (!/^\d{1,5}$/.test(port) || !/^\/devtools\/browser\/[\w-]+$/.test(browser)) {
  throw Error("Invalid test browser endpoint");
}
const local = "127.0.0.1:" + port;
async function get(path) {
  const res = await fetch("http://" + local + path, {
    signal: AbortSignal.timeout(3000), redirect: "error",
  });
  if (!res.ok) throw Error("Missing test browser metadata");
  return res.json();
}
const version = await get("/json/version");
if (new URL(version.webSocketDebuggerUrl).pathname !== browser) throw Error("Browser changed");
const targets = await get("/json/list");
const views = targets.filter((target) => target.type === "page" || target.type === "webview");
const pages = views.filter((target) =>
  /^https?:\/\/tauri\.localhost\/(?:index\.html)?(?:[?#].*)?$/.test(target.url));
if (pages.length !== 1) {
  throw Error(`Expected one desktop chat page, found ${pages.length} in ${views.length} views (${targets.length} targets)`);
}
const path = new URL(pages[0].webSocketDebuggerUrl).pathname;
if (!/^\/devtools\/page\/[\w-]+$/.test(path)) throw Error("Unexpected test target");

// Inspect the same control after the API settles. A host journal on its own
// cannot prove that the actual client received and rendered a reply.
function inspect(n) {
  const root = document.querySelector(".lobe-chat__inner");
  if (!root) return { mounted: false };
  const viewport = root.parentElement;
  const marker = "Round " + n + " ready";
  const matches = [...root.querySelectorAll("[data-message-id]")].filter(
    (node) => node.innerText.includes(marker) && node.getClientRects().length > 0,
  );
  const clip = viewport.getBoundingClientRect();
  const visible = matches.some((node) => {
    const r = node.getBoundingClientRect();
    return r.height > 0 && r.bottom > clip.top && r.top < clip.bottom;
  });
  return {
    mounted: true, visible, matches: matches.length,
    rows: root.querySelectorAll("[data-message-id]").length,
    nodes: root.querySelectorAll("*").length,
    virtualized: root.dataset.virtualized === "true",
    gap: Math.round(viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight),
  };
}

const socket = new WebSocket("ws://" + local + path);
await new Promise((resolve, reject) => {
  socket.onopen = resolve;
  socket.onerror = () => reject(Error("Cannot open test page"));
});
try {
  for (let id = 1; id <= 20; id++) {
    const state = await new Promise((resolve, reject) => {
      socket.onmessage = ({ data }) => {
        const response = JSON.parse(data);
        if (response.id !== id) return;
        const value = response.result?.result?.value;
        if (!value) reject(Error("DOM inspection failed"));
        else resolve(value);
      };
      socket.send(JSON.stringify({ id, method: "Runtime.evaluate",
        params: { expression: "(" + inspect.toString() + ")(" + turn + ")", returnByValue: true } }));
    });
    if (state.visible && state.matches === 1 && (turn < 100 || (state.virtualized && state.rows < 100))) {
      console.log("PASS rendered turn", turn, JSON.stringify(state));
      break;
    }
    if (id === 20) throw Error("Missing or unbounded visible reply " + turn + " " + JSON.stringify(state));
    await sleep(250);
  }
} finally {
  socket.close();
}
