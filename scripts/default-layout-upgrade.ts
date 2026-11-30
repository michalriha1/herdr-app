// Run on Linux from the repository root:
// bun scripts/default-layout-upgrade.ts /path/to/released-0.1.18 /path/to/candidate
import assert from "node:assert/strict";
import { mkdir, readdir } from "node:fs/promises";
import { resolve } from "node:path";

const [released, candidate] = process.argv.slice(2).map(path => resolve(path));
assert(released && candidate, "Pass the 0.1.18 release binary and the candidate binary.");
assert(process.platform === "linux", "This test needs the Linux sandbox.");
const name = "default-upgrade-" + process.pid;
const home = "/var/tmp/herdr-app-" + name + "/home";
const env = { ...process.env, HERDR_APP_SANDBOX: name, HERDR_APP_HOME: home };
let binary = released;

function sandbox(...args: string[]) {
  const out = Bun.spawnSync(["scripts/sandbox", ...args], {
    env: { ...env, HERDR_APP_BIN: binary }, stderr: "inherit",
    stdout: args[0] === "restart" || args[0] === "down" ? "inherit" : "pipe",
  });
  const stdout = out.stdout?.toString() ?? "";
  assert.equal(out.exitCode, 0, args.join(" ") + (stdout ? "\n" + stdout : ""));
  return stdout;
}
const run = (action: string, args = {}) => JSON.parse(sandbox("do", action, JSON.stringify(args)));
const file = (path: string) => Bun.file(home + "/" + path);
const read = (path: string) => file(path).json();
const store = (name: string) => read("data/" + name + "/store.json");
async function sidebarStore(key: string) {
  const dir = "data/sheet-side";
  for (const name of await readdir(home + "/" + dir)) {
    if (!/^store-[a-f0-9]+\.json$/.test(name)) continue;
    const data = await read(dir + "/" + name);
    if (key in data) return data;
  }
  throw new Error("Missing saved " + key);
}
async function until(check: () => Promise<void>) {
  for (let i = 0; ; i++) {
    try { await check(); return; }
    catch (error) {
      if (i === 79) throw error;
      await Bun.sleep(125);
    }
  }
}
function start(next: string) {
  binary = next;
  sandbox("restart");
}
async function shown() {
  const status = JSON.parse(sandbox("status"));
  assert.equal(status.layout, "main");
  assert.deepEqual(status.errors, []);
  return status;
}
const hasPanel = async (id: string) => {
  const { nodes } = await read("layouts/.state/main.json");
  assert.equal(nodes.panel.hidden, false);
  assert.equal(nodes["panel-body"]?.active ?? "files", id);
};
const savedWidth = async () => (await read("layouts/.state/main.json")).nodes.sidebar?.size?.px;
async function terminalPin(address: string) {
  const record = JSON.parse(sandbox("hc", "get", address, "--json"));
  assert.equal(record.labels["herdr.pinned"], "1");
}

try {
  await mkdir(home, { recursive: true });
  await Bun.write(file("shared.json"), JSON.stringify({ "frame.welcomed": "skipped" }));
  start(released);
  const argv = ["sh", "-c", "printf '\\033]7501;state=working:app=codex\\033\\\\'; exec sleep 10000"];
  const first = run("space.new", { name: "Files", argv });
  await until(async () => assert.equal((await shown()).space, first.space));
  run("layout.show", { id: "panel" });
  await until(async () => {
    await hasPanel("files");
    assert.equal(JSON.parse((await store("tabs")).panels)[first.space], "files");
  });
  const second = run("space.new", { name: "Changes" });
  await until(async () => assert.equal((await shown()).space, second.space));
  run("layout.select", { stack: "panel-body", child: "changes" });
  run("layout.show", { id: "panel" });
  run("layout.resize", { id: "panel", px: 411 });
  run("layout.resize", { id: "sidebar", px: 44 });
  await until(async () => assert.equal(JSON.parse((await store("agents")).changed)[first.terminal]?.s, "working"));
  run("terminal.pin", { terminal: first.terminal, pinned: true });
  await until(async () => {
    await hasPanel("changes");
    await terminalPin(first.terminal);
    assert.equal(await savedWidth(), 44);
    assert.equal(JSON.parse((await store("tabs")).panels)[second.space], "changes");
    assert.equal(JSON.parse((await store("agents")).changed)[first.terminal].s, "working");
  });
  const oldTabs = await store("tabs");
  const oldAgents = await store("agents");
  const oldAt = JSON.parse(oldAgents.changed)[first.terminal].at;

  start(candidate);
  await until(async () => {
    await shown();
    await hasPanel("changes");
    await terminalPin(first.terminal);
    assert.equal(await savedWidth(), 44);
    assert.equal((await read("layouts/.state/main.json")).nodes.panel.size.px, 411);
    assert.equal((await store("sheet-tabs")).panels, oldTabs.panels);
    assert.equal(JSON.parse((await sidebarStore("agents.changed"))["agents.changed"])[first.terminal].at, oldAt);
  });
  assert.equal((await read("layouts/main.json")).title, "Herdr");
  assert.deepEqual(await store("agents"), oldAgents);
  assert.deepEqual(await store("tabs"), oldTabs);
  run("space.select", { id: first.space });
  await until(() => hasPanel("files"));
  const tabs = await store("sheet-tabs");
  const agents = await sidebarStore("agents.changed");

  start(released);
  await until(() => hasPanel("files"));
  assert.equal((await read("layouts/main.json")).title, undefined);
  assert.equal(await file("layouts/main-edited.json").exists(), false);
  assert.deepEqual(await store("sheet-tabs"), tabs);
  await terminalPin(first.terminal);

  for (let restart = 0; restart < 3; restart++) {
    start(candidate);
    await until(() => hasPanel("files"));
    assert.equal(await file("layouts/main-edited.json").exists(), false);
    assert.deepEqual(await store("sheet-tabs"), tabs);
    assert.deepEqual(await sidebarStore("agents.changed"), agents);
  }
  run("layout.reset", { name: "main" });
  await until(async () => {
    assert.equal(await savedWidth().catch(() => undefined), undefined);
    assert.equal(JSON.parse((await store("sheet-tabs")).panels)[first.space], null);
  });
  const resetTabs = await store("sheet-tabs");
  assert.equal(resetTabs["default-import.v1"], tabs["default-import.v1"]);
  assert.deepEqual(JSON.parse(resetTabs.panels), { ...JSON.parse(tabs.panels), [first.space]: null });
  assert.deepEqual(await sidebarStore("agents.changed"), agents);
  assert.deepEqual(await store("tabs"), oldTabs);
  start(candidate);
  await until(async () => assert.equal((await shown()).space, first.space));
  assert.deepEqual(await store("sheet-tabs"), resetTabs);
  assert.deepEqual(await sidebarStore("agents.changed"), agents);
  console.log("Default layout state survived upgrade, downgrade, re-upgrade and restart.");
} finally {
  sandbox("down");
}
