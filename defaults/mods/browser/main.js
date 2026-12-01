// A web page in a pane: back, forward, reload, an address bar, and a native
// WebView. Props: { url, id, engine? } (engine "chromium": Chromium, in a
// Herdr built with it; else the system's WebKit). `id` names the page; tabs opened by `url_drop`,
// by a page's new-window links and by Cmd-click get one. The last address is
// kept in shared storage so a restart reopens it.
import { View, div } from "gpui-kit";
import { h_flex, v_flex, InputState, Input } from "gpui-base";
import {
  WebView, webview, webviewGo, webviewClose, newWebviewId, props, panes, spaces, run,
  shared, setShared, nextCommand, theme, exec,
} from "herdr";

const STORE = "browser.urls";

function saved() {
  const urls = shared(STORE);
  return urls && typeof urls === "object" ? urls : {};
}

function remember(id, url) {
  const urls = saved();
  if (urls[id] === url) return;
  // Drop addresses of pages whose panes are gone.
  const live = new Set(panes().map((p) => p.props?.id).filter(Boolean));
  const next = {};
  for (const [key, value] of Object.entries(urls)) if (live.has(key)) next[key] = value;
  next[id] = url;
  setShared(STORE, next);
}

export default class Browser extends View {
  init(_props, cx) {
    const p = props() ?? {};
    this.id = p.id || newWebviewId();
    this.engine = p.engine === "chromium" ? "chromium" : null;
    // What the page opens with; later loads go through webviewGo.
    this.url = saved()[this.id] || p.url || "about:blank";
    this.input = InputState.new({ value: this.url === "about:blank" ? "" : this.url, placeholder: "Search or enter address" });
    this.typing = false;
    this.input.on("focus", (_e, cx) => { this.typing = true; cx.notify(); });
    this.input.on("blur", (_e, cx) => { this.typing = false; this.syncInput(); cx.notify(); });
    this.input.on("submit", (_e, cx) => {
      const text = this.input.value().trim();
      if (!text) return;
      webviewGo(this.id, "load", text);
      webviewGo(this.id, "focus");
      cx.notify();
    });
    this.lastUrl = null;
    this.lastTitle = null;
    if (this.url === "about:blank") cx.timer.after(150, () => this.input.focus());
    cx.spawn(async (cx) => {
      for (;;) {
        const command = await nextCommand();
        if (command === "focus") webviewGo(this.id, "focus");
        if (command === "address") this.input.focus();
        if (command === "reload") webviewGo(this.id, "reload");
        if (command === "back") webviewGo(this.id, "back");
        if (command === "forward") webviewGo(this.id, "forward");
        cx.notify();
      }
    });
  }

  async close() {
    webviewClose(this.id);
  }

  pane() {
    return panes().find((p) => p.props?.id === this.id) ?? null;
  }

  syncInput() {
    const status = webview(this.id);
    if (!this.typing && status?.url && status.url !== "about:blank" && this.input.value() !== status.url) {
      this.input.set_value(status.url);
    }
  }

  // Follows the page: remembers its address and names the tab after it,
  // unless someone named the tab.
  follow(status, pane) {
    if (!status) return;
    if (status.url && status.url !== this.lastUrl) {
      this.lastUrl = status.url;
      if (status.url !== "about:blank") remember(this.id, status.url);
      this.syncInput();
    }
    const title = (status.title || "").trim().slice(0, 40);
    if (title && title !== this.lastTitle && pane) {
      const tab = spaces().flatMap((s) => s.tabs).find((t) => t.id === pane.tab);
      if (tab && (!tab.named || tab.name === this.lastTitle)) run("tab.rename", { id: tab.id, name: title });
      this.lastTitle = title;
    }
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

  render() {
    const t = theme();
    const status = webview(this.id);
    const pane = this.pane();
    this.follow(status, pane);
    const loading = status?.loading ?? false;
    const bar = h_flex().h(34).flex_none().px(6).gap(2).items_center().border_b_1().border_color(t.border).bg(t.chrome)
      .child(this.button("back", "‹", status?.canGoBack ?? false, () => webviewGo(this.id, "back")))
      .child(this.button("forward", "›", status?.canGoForward ?? false, () => webviewGo(this.id, "forward")))
      .child(this.button("reload", loading ? "×" : "↻", Boolean(status), () => webviewGo(this.id, loading ? "stop" : "reload")))
      .child(div().id("address").flex_1().min_w(0).h(24).mx(4).px(8).flex().items_center().rounded(6).border_1()
        .border_color(this.typing ? t.accent : t.border).bg(t.background).cursor_text()
        .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
        .child(Input.new(this.input).flex_1().h_full().text_size(12).text_color(t.foreground)))
      .child(this.button("external", "↗", Boolean(status?.url && status.url !== "about:blank"), () => {
        exec("open", [status.url]).catch(() => {});
      }));
    return v_flex().size_full().bg(t.background)
      .child(bar)
      .child(div().flex_1().min_h(0).child(
        WebView.new(this.id, { url: this.url, pane: pane?.pane ?? null, newTabMod: "browser", engine: this.engine }),
      ));
  }
}
