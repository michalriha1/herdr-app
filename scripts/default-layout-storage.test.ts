import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";

async function harness() {
  const data = new Map<string, string>();
  const tasks: Promise<void>[] = [];
  const actions: unknown[] = [];
  const files = new Map<string, string | Error>();
  let reads = 0;
  let failFlush = false;
  let part = "";
  const globals = {
    View: class {}, checking: () => false, appHome: () => "/app", props: () => ({ part }),
    ScrollHandle: { new: () => ({}) }, window: () => ({ visible: true }), agents: () => [], spaces: () => [],
    readTextFile: async (path: string) => {
      reads++;
      const source = files.get(path.split("/")[3]!);
      if (source instanceof Error) throw source;
      return source ?? null;
    },
    localStorage: {
      getItem: (key: string) => data.get(key),
      setItem: (key: string, value: string) => data.set(key, value),
      removeItem: (key: string) => data.delete(key),
      flush: async () => { if (failFlush) throw new Error("write failed"); },
    },
    console: { error: (message: string) => actions.push(message) },
    run: (...args: unknown[]) => actions.push(args),
    hc: async (args: string[]) => { actions.push(args); return { code: 0 }; },
  };
  const cx = {
    notify() {},
    spawn(fn: (context: unknown) => Promise<void>) { tasks.push(fn(cx)); },
    timer: { every() {}, after() {} },
  };
  async function load(name: string, entry: string, keys: string[], extras = {}) {
    const source = (await readFile(new URL("../defaults/mods/" + name + "/" + entry, import.meta.url), "utf8"))
      .replace(/^import .*;\n/gm, "").replace(/^export (default )?/gm, "");
    const bindings = { ...globals, ...extras };
    return new Function(...Object.keys(bindings), source + "\nreturn {" + keys.join(",") + "};")(...Object.values(bindings));
  }
  const sideLegacy = await load("sheet-side", "legacy.js", ["record", "readLegacy", "importLegacy", "legacyImported"]);
  const { AgentList } = await load("sheet-side", "agents.js", ["AgentList"]);
  const { SpaceList } = await load("sheet-side", "spaces.js", ["SpaceList"]);
  SpaceList.prototype.refreshMachines = () => {};
  const { SheetSide } = await load("sheet-side", "main.js", ["SheetSide"], { ...sideLegacy, AgentList, SpaceList });
  const tabsLegacy = await load("sheet-tabs", "legacy.js", ["record", "readLegacy", "importLegacy", "legacyImported"]);
  const { Tabs } = await load("sheet-tabs", "main.js", ["Tabs"], tabsLegacy);
  function side(role: string) {
    part = role;
    const view = new SheetSide();
    view.init({}, cx);
    return view;
  }
  function tabs() {
    const view = new Tabs();
    view.init({}, cx);
    return view;
  }
  return {
    data, files, actions, cx, side, tabs,
    async settled() { await Promise.all(tasks.splice(0)); },
    reads: () => reads,
    failFlush(value: boolean) { failFlush = value; },
  };
}

function stored(values: Record<string, unknown>) {
  return JSON.stringify(Object.fromEntries(Object.entries(values).map(([key, value]) => [key, JSON.stringify(value)])));
}

test("the first tab render waits for saved choices and reloads keep newer choices", async () => {
  const h = await harness();
  h.files.set("tabs", stored({ panels: { s1: "files", s2: "changes", s3: null } }));
  const view = h.tabs();
  view.syncPanel({ id: "s1" }, { hidden: true }, {}, ["files", "changes"]);
  expect(h.actions).toEqual([]);
  await h.settled();
  view.syncPanel({ id: "s1" }, { hidden: true }, {}, ["files", "changes"]);
  expect(h.actions).toEqual([["layout.select", { stack: "panel-body", child: "files" }], ["layout.show", { id: "panel" }]]);
  expect(view.panels).toEqual({ s1: "files", s2: "changes", s3: null });
  h.data.set("panels", "{}");
  const reloaded = h.tabs();
  await h.settled();
  expect(reloaded.panels).toEqual({});
  expect(h.reads()).toBe(1);
});

test("simultaneous sidebar copies preserve destination folds and load reconnect details", async () => {
  const h = await harness();
  const machine = { name: "cloud", target: "user@cloud" };
  h.files.set("spaces", stored({ "machines.folded": ["cloud", null], "machines.reconnecting": { cloud: { machine, removed: true, busy: true } } }));
  const a = h.side("spaces");
  const b = h.side("spaces");
  h.data.set("machines.folded", "[]");
  await h.settled();
  for (const view of [a, b]) {
    expect([...view.spaces.folded]).toEqual([]);
    expect(view.spaces.reconnecting.cloud).toEqual({ machine, removed: true, busy: false });
  }
  expect(h.data.get("machines.folded")).toBe("[]");
});

test("agent ages survive normalization and an explicit unpin cancels a live legacy retry", async () => {
  const h = await harness();
  h.files.set("agents", stored({ changed: { t1: { s: "done", at: 123 }, "cloud/t2": { s: "working", at: 456 } }, pins: ["cloud/t2", "offline/t3"] }));
  const view = h.side("agents");
  await h.settled();
  const list = view.agents;
  list.track([{ address: "t1", status: "idle" }], 999);
  expect(list.changed).toEqual({ t1: { status: "idle", at: 123 }, "cloud/t2": { status: "working", at: 456 } });
  list.retryLegacyPins([], h.cx);
  expect(list.legacyPins()).toEqual(["cloud/t2", "offline/t3"]);
  list.retryLegacyPins([{ address: "cloud/t2", state: "live" }], h.cx);
  list.togglePin({ address: "cloud/t2", pinned: false }, h.cx);
  await h.settled();
  expect(h.actions).toEqual([["label", "cloud/t2", "herdr.pinned=1"], ["label", "cloud/t2", "herdr.pinned="]]);
  expect(list.legacyPins()).toEqual(["offline/t3"]);
  list.retryLegacyPins([{ address: "offline/t3", state: "live", labels: { "herdr.pinned": "1" } }], h.cx);
  expect(list.legacyPins()).toEqual([]);
});

test.each(["{", stored({ panels: { s1: 7 } }), new Error("cannot read")])("legacy read failure leaves room for retry (%s)", async source => {
  const h = await harness();
  h.files.set("tabs", source);
  const view = h.tabs();
  await h.settled();
  view.syncPanel({ id: "s1" }, { hidden: true }, {}, []);
  expect(h.data.size).toBe(0);
  h.files.set("tabs", stored({ panels: { s1: "changes" } }));
  const retry = h.tabs();
  await h.settled();
  expect(retry.panels).toEqual({ s1: "changes" });
});

test("a failed flush is retried and never overwrites values already written", async () => {
  const h = await harness();
  h.failFlush(true);
  h.files.set("tabs", stored({ panels: { s1: "files" } }));
  h.tabs();
  await h.settled();
  expect(h.data.has("default-import.v1")).toBe(false);
  h.failFlush(false);
  h.files.set("tabs", stored({ panels: { s1: "changes" } }));
  const retry = h.tabs();
  await h.settled();
  expect(retry.panels).toEqual({ s1: "files" });
  expect(h.data.get("default-import.v1")).toBe("true");
});

test("a fresh home records the missing source once", async () => {
  const h = await harness();
  const first = h.tabs();
  await h.settled();
  expect(first.panels).toEqual({});
  h.tabs();
  await h.settled();
  expect(h.reads()).toBe(1);
});
