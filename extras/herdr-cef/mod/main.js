// A Chromium page in a pane, drawn from frames the herdr-cef host renders
// off-screen. Props: { url, id }. Everything Herdr draws (menus, the palette,
// toasts) stays above the page, because the page is just an image here.
//
// Dropping links on the sidebar: the page can't start a system drag, so when
// you drag a link the host tells us and we watch where you let go. Letting go
// left of the page (over the sidebar) opens it as a new tab.
import { View, div, image } from "gpui-kit";
import { h_flex, v_flex, InputState, Input } from "gpui-base";
import { props, panes, spaces, run, shared, setShared, nextCommand, theme, exec, notify } from "herdr";
import { MOD, open, Lines } from "./host.js";

const STORE = "cef-browser.urls";
const SCALE = 2;

function newId() {
  return `cef-${Date.now().toString(36)}${Math.floor(Math.random() * 1e6).toString(36)}`;
}

function normalize(text) {
  text = text.trim();
  if (!text) return "about:blank";
  if (/^[a-z][a-z0-9+.-]*:/i.test(text)) return text;
  if (!/\s/.test(text) && (text.includes(".") || text.startsWith("localhost"))) {
    return (/^(localhost|127\.|0\.0\.0\.0)/.test(text) ? "http://" : "https://") + text;
  }
  return "https://duckduckgo.com/?q=" + encodeURIComponent(text);
}

function remember(id, url) {
  const urls = shared(STORE) && typeof shared(STORE) === "object" ? shared(STORE) : {};
  if (urls[id] === url) return;
  const live = new Set(panes().map((p) => p.props?.id).filter(Boolean));
  const next = {};
  for (const [k, v] of Object.entries(urls)) if (live.has(k)) next[k] = v;
  next[id] = url;
  setShared(STORE, next);
}

const CURSORS = {
  pointer: (el) => el.cursor_pointer(),
  text: (el) => el.cursor_text(),
  crosshair: (el) => el.cursor_crosshair(),
  "ew-resize": (el) => el.cursor_ew_resize(),
  "ns-resize": (el) => el.cursor_ns_resize(),
  grab: (el) => el.cursor_grab(),
  grabbing: (el) => el.cursor_grabbing(),
  "not-allowed": (el) => el.cursor_not_allowed(),
};

// Cmd shortcuts the page handles itself; everything else with Cmd stays Herdr's.
const EDIT = { c: "copy", x: "cut", v: "paste", a: "selectAll", z: "undo" };

export default class CefBrowser extends View {
  init(_props, cx) {
    const p = props() ?? {};
    this.id = p.id || newId();
    const urls = shared(STORE);
    this.url = (urls && urls[this.id]) || p.url || "about:blank";
    this.status = { url: "", title: "", loading: false, canGoBack: false, canGoForward: false };
    // Per strip: the newest file and the one before (drawn under it), and where it sits.
    this.strips = [];
    this.size = null;
    this.cursor = "default";
    this.error = null;
    this.drag = null;
    this.lastTitle = null;
    this.handle = cx.focus_handle();
    this.input = InputState.new({ value: this.url === "about:blank" ? "" : this.url, placeholder: "Search or enter address" });
    this.typing = false;
    this.input.on("focus", (_e, cx) => { this.typing = true; cx.notify(); });
    this.input.on("blur", (_e, cx) => { this.typing = false; cx.notify(); });
    this.input.on("submit", (_e, cx) => {
      this.send({ op: "nav", action: "load", url: normalize(this.input.value()) });
      this.handle.focus();
      this.send({ op: "focus", on: true });
      cx.notify();
    });
    if (this.url === "about:blank") cx.timer.after(150, () => this.input.focus());
    cx.spawn(async (cx) => this.connect(cx));
    cx.spawn(async (cx) => {
      for (;;) {
        const command = await nextCommand();
        if (command === "focus") { this.handle.focus(); this.send({ op: "focus", on: true }); }
        if (command === "address") this.input.focus();
        cx.notify();
      }
    });
  }

  async connect(cx) {
    try {
      this.socket = await open(cx);
    } catch (error) {
      this.error = String(error?.message ?? error);
      console.error(`cef-browser: ${this.error}`);
      cx.notify();
      return;
    }
    this.opened = false;
    if (this.size) this.openPage();
    const lines = new Lines();
    for (;;) {
      const bytes = await this.socket.read();
      if (!bytes) break;
      for (const event of lines.push(bytes)) this.event(event);
      cx.notify();
    }
    this.socket = null;
    this.error = "The Chromium host stopped. Reload the tab to restart it.";
    cx.notify();
  }

  send(command) {
    if (!this.socket) return;
    this.socket.write(JSON.stringify({ id: this.id, ...command }) + "\n").catch(() => {});
  }

  openPage() {
    if (!this.socket || !this.size) return;
    this.opened = true;
    this.send({ op: "open", url: this.url, width: this.size.width, height: this.size.height, scale: SCALE });
  }

  event(e) {
    switch (e.ev) {
      case "frame":
        if (e.full || this.strips.length !== e.count) this.strips = new Array(e.count).fill(null);
        for (const s of e.strips) {
          const old = this.strips[s.i];
          this.strips[s.i] = { file: s.file, prev: old && !e.full ? old.file : null, y: s.y, h: s.h };
        }
        break;
      case "state":
        this.status = { ...this.status, ...Object.fromEntries(Object.entries(e).filter(([k]) => k !== "ev" && k !== "id")) };
        if (e.url) {
          if (e.url !== "about:blank") remember(this.id, e.url);
          if (!this.typing) this.input.set_value(e.url === "about:blank" ? "" : e.url);
        }
        if (e.title) this.retitle(e.title);
        break;
      case "cursor":
        this.cursor = e.kind;
        break;
      case "open":
        run("tab.new", { mod: MOD, props: { url: e.url, id: newId() }, focus: !e.background });
        break;
      case "drag":
        this.drag = e;
        break;
      case "error":
        notify({ title: "Chromium", body: e.message });
        break;
    }
  }

  retitle(title) {
    title = title.trim().slice(0, 40);
    const pane = panes().find((p) => p.props?.id === this.id);
    if (!title || title === this.lastTitle || !pane) return;
    const tab = spaces().flatMap((s) => s.tabs).find((t) => t.id === pane.tab);
    if (tab && (!tab.named || tab.name === this.lastTitle)) run("tab.rename", { id: tab.id, name: title });
    this.lastTitle = title;
  }

  async close() {
    this.send({ op: "close" });
    this.socket?.close();
  }

  mouse(kind, e) {
    const at = e.local_position;
    if (!at) return;
    this.send({ op: "mouse", kind, x: at.x, y: at.y, button: e.button ?? e.pressed_button, held: e.pressed_button, clicks: e.click_count ?? 1, mods: e.modifiers });
  }

  key(kind, e, cx) {
    const m = e.modifiers;
    if (kind === "down" && m.platform && !m.control && !m.alt) {
      const k = e.key.toLowerCase();
      if (k === "z" && m.shift) { this.send({ op: "edit", action: "redo" }); cx.stop_propagation(); return; }
      if (EDIT[k] && !m.shift) { this.send({ op: "edit", action: EDIT[k] }); cx.stop_propagation(); return; }
      if (k === "[" ) { this.send({ op: "nav", action: "back" }); cx.stop_propagation(); return; }
      if (k === "]") { this.send({ op: "nav", action: "forward" }); cx.stop_propagation(); return; }
      if (k === "r") { this.send({ op: "nav", action: "reload" }); cx.stop_propagation(); return; }
      if (k === "l") { this.input.focus(); cx.stop_propagation(); return; }
      return; // Herdr's shortcut
    }
    if (kind === "up" && m.platform) return;
    this.send({ op: "key", kind, key: e.key, char: e.key_char ?? null, mods: m, repeat: Boolean(e.is_held) });
    cx.stop_propagation();
  }

  // A link dragged out of the page and let go: left of the page means the sidebar.
  release(e) {
    const drag = this.drag;
    this.drag = null;
    this.send({ op: "drag-end" });
    if (!drag?.url || !e.local_position) return;
    if (e.local_position.x < 0) run("tab.new", { mod: MOD, props: { url: drag.url, id: newId() } });
  }

  button(id, label, enabled, action) {
    const t = theme();
    return div().id(id).w(26).h(24).flex().items_center().justify_center().rounded(6)
      .text_size(15).text_color(enabled ? t.foreground : t.dim)
      .when(enabled, (el) => el.cursor_pointer().hover((s) => s.bg(t.hover)).on_click((_e, cx) => {
        cx.stop_propagation();
        action();
        cx.notify();
      }))
      .child(label);
  }

  page() {
    const t = theme();
    let el = div().id("page").relative().flex_1().min_h(0).overflow_hidden().bg(t.background)
      .track_focus(this.handle)
      .on_size_change((size, cx) => {
        const next = { width: Math.round(size.width), height: Math.round(size.height) };
        if (this.size && next.width === this.size.width && next.height === this.size.height) return;
        this.size = next;
        if (!this.opened) this.openPage();
        else this.send({ op: "resize", ...next, scale: SCALE });
        cx.notify();
      })
      .on_mouse_down("left", (e, cx) => { this.handle.focus(); this.send({ op: "focus", on: true }); this.mouse("down", e); cx.stop_propagation(); })
      .on_mouse_down("right", (e, cx) => { this.mouse("down", e); cx.stop_propagation(); })
      .on_mouse_down("middle", (e, cx) => { this.mouse("down", e); cx.stop_propagation(); })
      .on_mouse_up("left", (e) => this.mouse("up", e))
      .on_mouse_up("right", (e) => this.mouse("up", e))
      .on_mouse_up("middle", (e) => this.mouse("up", e))
      .on_window_mouse_up("left", (e, cx) => { if (this.drag) { this.release(e); cx.notify(); } })
      .on_mouse_move((e) => this.mouse("move", e))
      .on_hover((hovered) => { if (!hovered) this.send({ op: "mouse", kind: "leave", x: -1, y: -1 }); })
      .on_scroll_wheel((e, cx) => {
        const at = e.local_position;
        if (!at) return;
        this.send({ op: "wheel", x: at.x, y: at.y, dx: Math.round(e.delta.x), dy: Math.round(e.delta.y), mods: e.modifiers });
        cx.stop_propagation();
      })
      .on_key_down((e, cx) => this.key("down", e, cx))
      .on_key_up((e, cx) => this.key("up", e, cx));
    el = (CURSORS[this.cursor] ?? ((x) => x.cursor_default()))(el);
    // Each strip's newest image over the one before, so one still loading never shows a gap.
    for (const strip of this.strips) {
      if (!strip) continue;
      for (const file of [strip.prev, strip.file]) {
        if (file) el = el.child(image(`mods/${MOD}/.frames/${file}`).absolute().left(0).top(strip.y).w_full().h(strip.h));
      }
    }
    if (this.error) {
      el = el.child(div().absolute().size_full().flex().items_center().justify_center().p(24)
        .text_size(12.5).text_color(t.dim).child(this.error));
    }
    if (this.drag?.url) {
      el = el.child(div().absolute().top(8).left(8).px(10).py(5).rounded(8).bg(t.accent).text_color(t.accent_foreground ?? t.background)
        .text_size(12).child("Release over the sidebar to open in a new tab"));
    }
    return el;
  }

  render() {
    const t = theme();
    const s = this.status;
    const bar = h_flex().h(34).flex_none().px(6).gap(2).items_center().border_b_1().border_color(t.border).bg(t.chrome)
      .child(this.button("back", "‹", s.canGoBack, () => this.send({ op: "nav", action: "back" })))
      .child(this.button("forward", "›", s.canGoForward, () => this.send({ op: "nav", action: "forward" })))
      .child(this.button("reload", s.loading ? "×" : "↻", Boolean(this.socket), () => this.send({ op: "nav", action: s.loading ? "stop" : "reload" })))
      .child(div().id("address").flex_1().min_w(0).h(24).mx(4).px(8).flex().items_center().rounded(6).border_1()
        .border_color(this.typing ? t.accent : t.border).bg(t.background).cursor_text()
        .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
        .child(Input.new(this.input).flex_1().h_full().text_size(12).text_color(t.foreground)))
      .child(this.button("external", "↗", Boolean(s.url && s.url !== "about:blank"), () => exec("open", [s.url]).catch(() => {})));
    return v_flex().size_full().bg(t.background).child(bar).child(this.page());
  }
}
