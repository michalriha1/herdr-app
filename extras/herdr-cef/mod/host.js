// The herdr-cef host: finds or starts it, and one connection per page view.
// Everything here is plain mod API: exec, fs and net. Herdr itself knows
// nothing about Chromium.
import { connect } from "net";
import { readFile, exists } from "fs/promises";
import { exec, appHome, home } from "herdr";

export const MOD = "cef-browser";
export const modDir = () => `${appHome()}/mods/${MOD}`;
export const framesDir = () => `${modDir()}/.frames`;
// One host per Herdr home, its state under the person's home (mods may read there).
function hash(text) {
  let h = 2166136261;
  for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 16777619) >>> 0;
  return h.toString(16);
}
const stateDir = () => `${home()}/.local/share/herdr-cef/state-${hash(appHome())}`;

// Where the host app may be: next to the mod, or installed per user.
const candidates = () => [
  `${modDir()}/.host/herdr-cef.app/Contents/MacOS/herdr-cef`,
  `${home()}/.local/share/herdr-cef/herdr-cef.app/Contents/MacOS/herdr-cef`,
];

const sleep = (cx, ms) => cx.sleep(ms);

// fs throws (not rejects) for a path outside the mod's read roots.
async function present(path) {
  try { return await exists(path); } catch { return false; }
}

async function portFile() {
  try {
    const [port, token] = (await readFile(`${stateDir()}/port`, "utf8")).trim().split(/\s+/);
    return port && token ? { port: Number(port), token } : null;
  } catch { return null; }
}

function token() {
  let t = "";
  for (let i = 0; i < 32; i++) t += Math.floor(Math.random() * 16).toString(16);
  return t;
}

// One start at a time across every copy of the mod (they share this VM). A
// reload can strand the copy that started it, so the claim expires.
const shared = (globalThis[Symbol.for("herdr.cef-browser.host")] ??= { starting: null, since: 0 });

async function start(cx) {
  let binary = null;
  for (const path of candidates()) {
    if (await present(path)) { binary = path; break; }
  }
  if (!binary) throw new Error("herdr-cef is not installed: run extras/herdr-cef/install.sh");
  const secret = token();
  // Detached: the host outlives this call and quits on its own when idle. No
  // stdio of ours, and we don't wait for exec: it may wait on the whole group.
  exec("/bin/sh", ["-c", 'mkdir -p "$1" && nohup "$0" --state "$1" --frames "$2" --token "$3" </dev/null >"$1/host.log" 2>&1 &', binary, stateDir(), framesDir(), secret])
    .catch((error) => console.error(`cef-browser: starting herdr-cef: ${error?.message ?? error}`));
  for (let i = 0; i < 150; i++) {
    const found = await portFile();
    if (found && found.token === secret) return found;
    await sleep(cx, 100);
  }
  throw new Error(`herdr-cef did not start; see ${stateDir()}/host.log`);
}

async function hello(found) {
  const socket = await connect("127.0.0.1", found.port);
  await socket.write(JSON.stringify({ op: "hello", token: found.token }) + "\n");
  return socket;
}

/** A connection to the host, starting it when needed. */
export async function open(cx) {
  const found = await portFile();
  if (found) {
    try { return await hello(found); } catch { /* stale: start a new one */ }
  }
  if (!shared.starting || Date.now() - shared.since > 20000) {
    shared.since = Date.now();
    const starting = start(cx).finally(() => { if (shared.starting === starting) shared.starting = null; });
    shared.starting = starting;
  }
  return hello(await shared.starting);
}

/** Splits the host's ASCII JSON lines out of raw bytes. */
export class Lines {
  constructor() { this.rest = ""; }
  push(bytes) {
    let text = this.rest;
    for (let i = 0; i < bytes.length; i += 8192) {
      text += String.fromCharCode.apply(null, bytes.subarray(i, Math.min(i + 8192, bytes.length)));
    }
    const lines = text.split("\n");
    this.rest = lines.pop();
    const out = [];
    for (const line of lines) {
      if (!line) continue;
      try { out.push(JSON.parse(line)); } catch { /* ignore a torn line */ }
    }
    return out;
  }
}
