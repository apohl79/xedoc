"use strict";

window.XedocPluginPanels = class {
  constructor(api, context, run) {
    this.api = api;
    this.context = context;
    this.run = run;
    this.entries = new Map();
    this.selected = new Map();
    this.fullscreen = new Set();
    this.actions = [];
    this.composerButtons = [];
    this.key = null;
    this.refreshing = new Set();
    this.opening = new Map();
    this.browserPanels = new Map();
    this.container = document.getElementById("plugin-panels");
    this.tabs = document.getElementById("plugin-panel-tabs");
    this.frames = document.getElementById("plugin-panel-frames");
    this.divider = document.getElementById("plugin-panel-divider");
    this.newBrowserTab = document.getElementById("new-browser-tab");
    this.findRequestId = 0;
    this.findBar = this.createFindBar();
    document.addEventListener("keydown", (event) => {
      const platform = navigator.userAgentData?.platform || navigator.platform || "";
      const isMac = platform.toLowerCase().includes("mac");
      const findModifier = isMac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
      if (findModifier && !event.altKey && event.key.toLowerCase() === "f") {
        event.preventDefault();
        event.stopPropagation();
        this.openFind();
      } else if (event.key === "Escape" && !this.findBar.hidden) {
        event.preventDefault();
        this.closeFind();
      }
    }, true);
    this.newBrowserTab.addEventListener("click", () => this.run(() => {
      document.getElementById("session-menu").hidePopover();
      this.openEmptyWebsite();
    }));
    window.xedocOpenWebsite = (url, options = {}) => {
      const opener = this.entries.get(options.openerPanelId);
      return this.openWebsite(url, false, opener ? {
        key: opener.key,
        presentation: options.background || opener.presentation === "background" ? "background" : "foreground",
      } : {});
    };
    window.xedocActivateWebsite = (id) => {
      const entry = this.entries.get(id);
      if (!entry?.website || entry.key !== this.key) return;
      this.setWebsitePresentation(id, "foreground", entry.key);
    };
    window.xedocWebsiteState = (state) => {
      const entry = this.entries.get(state.id);
      if (!entry?.website) return;
      entry.title = state.title;
      entry.url = state.address;
      entry.address.value = state.address;
      entry.back.disabled = !state.canGoBack;
      entry.forward.disabled = !state.canGoForward;
      entry.error.textContent = state.error || "";
      entry.error.hidden = !state.error;
      entry.loading = state.loading === true;
      this.render();
    };
    window.xedocOpenFind = (panelId = null) => this.openFind(panelId);
    window.xedocPanelFindResult = (result, panelId, requestId) => {
      if (!this.findBar || this.findBar.hidden || panelId !== this.findPanelId
          || requestId !== this.findRequestId) return;
      this.findCount.textContent = result.matches ? `${result.activeMatchOrdinal}/${result.matches}` : "0/0";
    };
    const syncOverlay = () => this.layoutWebsite();
    new MutationObserver(syncOverlay).observe(document.body, {
      subtree: true, childList: true, attributes: true, attributeFilter: ["open", "aria-modal"],
    });
    document.addEventListener("toggle", syncOverlay, true);
    new ResizeObserver(() => this.layoutWebsite()).observe(this.frames);
    window.addEventListener("resize", () => this.layoutWebsite());
    const layout = document.getElementById("session-layout");
    const resize = (percentage) => {
      const width = Math.min(80, Math.max(20, percentage));
      layout.style.setProperty("--plugin-panel-width", `${width}%`);
      this.divider.setAttribute("aria-valuenow", String(Math.round(width)));
    };
    this.divider.addEventListener("pointerdown", (event) => {
      if (event.button !== 0) return;
      event.preventDefault();
      this.divider.setPointerCapture(event.pointerId);
      layout.classList.add("panel-resizing");
    });
    this.divider.addEventListener("pointermove", (event) => {
      if (!this.divider.hasPointerCapture(event.pointerId)) return;
      const bounds = layout.getBoundingClientRect();
      resize((bounds.right - event.clientX) / bounds.width * 100);
    });
    this.divider.addEventListener("pointerup", (event) => {
      if (this.divider.hasPointerCapture(event.pointerId)) {
        this.divider.releasePointerCapture(event.pointerId);
      }
    });
    this.divider.addEventListener("lostpointercapture", () => {
      layout.classList.remove("panel-resizing");
    });
    this.divider.addEventListener("keydown", (event) => {
      const width = Number(this.divider.getAttribute("aria-valuenow"));
      const next = { ArrowLeft: width + 5, ArrowRight: width - 5, Home: 20, End: 80 }[event.key];
      if (next === undefined) return;
      event.preventDefault();
      resize(next);
    });
    new MutationObserver(() => this.sync()).observe(document.getElementById("host-view"), {
      subtree: true, attributes: true, attributeFilter: ["hidden"],
    });
    window.addEventListener("message", (event) => {
      const current = this.context();
      if (!current || event.origin !== location.origin
        || event.source !== current.frame.contentWindow) return;
      if (event.data?.type === "xedoc-plugin-ready") this.publish(current);
      if (event.data?.type === "xedoc-plugin-open") {
        this.run(() => this.open(current, event.data));
      }
      if (event.data?.type === "xedoc-plugin-check") {
        this.checkTarget(current, event.data);
      }
      if (event.data?.type === "xedoc-plugin-composer") {
        this.run(() => this.composer(current, event.data));
      }
    });
    setInterval(() => this.refresh(), 2000);
  }

  createFindBar() {
    const bar = document.createElement("form");
    bar.className = "panel-find";
    bar.hidden = true;
    bar.setAttribute("role", "search");
    const input = document.createElement("input");
    input.type = "search";
    input.setAttribute("aria-label", "Find in panel");
    input.autocomplete = "off";
    const count = document.createElement("span");
    count.className = "panel-find-count";
    count.setAttribute("aria-live", "polite");
    const button = (label, text, action) => {
      const control = document.createElement("button");
      control.type = "button";
      control.title = label;
      control.setAttribute("aria-label", label);
      control.textContent = text;
      control.addEventListener("click", action);
      return control;
    };
    const close = button("Close search", "×", () => this.closeFind());
    const next = button("Next match", "⌄", () => this.stepFind(1));
    const previous = button("Previous match", "⌃", () => this.stepFind(-1));
    bar.append(input, count, previous, next, close);
    bar.addEventListener("submit", (event) => {
      event.preventDefault();
      this.stepFind(1);
    });
    input.addEventListener("input", () => this.searchPanel());
    document.getElementById("plugin-panels").append(bar);
    this.findInput = input;
    this.findCount = count;
    this.findBar = bar;
    return bar;
  }

  openFind(panelId = null) {
    const activeId = panelId || this.selected.get(this.key);
    const entry = this.entries.get(activeId);
    if (!entry || entry.key !== this.key) return;
    if (this.findPanelId && this.findPanelId !== activeId) this.clearFindPanel(this.findPanelId);
    this.findPanelId = activeId;
    this.findBar.hidden = false;
    this.findInput.value = "";
    this.findCount.textContent = "";
    this.findInput.focus();
    this.searchPanel();
  }

  searchPanel() {
    if (!this.findPanelId) return;
    const entry = this.entries.get(this.findPanelId);
    if (!entry) return;
    const requestId = ++this.findRequestId;
    if (entry?.website) {
      this.websiteCommand("find", { id: entry.panelId, query: this.findInput.value, requestId });
    } else {
      window.webkit?.messageHandlers?.xedocDesktop?.postMessage({
        kind: "panelFind", panelId: entry.panelId, frameUrl: entry.url, query: this.findInput.value, requestId,
      });
    }
  }

  stepFind(direction) {
    if (!this.findPanelId) return;
    const entry = this.entries.get(this.findPanelId);
    if (!entry) return;
    const requestId = ++this.findRequestId;
    if (entry?.website) {
      this.websiteCommand("find", {
        id: entry.panelId, query: this.findInput.value, forward: direction > 0, requestId,
      });
    } else {
      window.webkit?.messageHandlers?.xedocDesktop?.postMessage({
        kind: "panelFind", panelId: entry.panelId, frameUrl: entry.url,
        query: this.findInput.value, forward: direction > 0, requestId,
      });
    }
  }

  closeFind() {
    this.clearFindPanel(this.findPanelId);
    this.findPanelId = null;
    this.findInput.value = "";
    this.findCount.textContent = "";
    this.findBar.hidden = true;
    this.tabs.querySelector('[aria-selected="true"]')?.focus();
  }

  clearFindPanel(panelId) {
    const entry = this.entries.get(panelId);
    const requestId = ++this.findRequestId;
    if (entry?.website) this.websiteCommand("stopFind", { id: entry.panelId, requestId });
    else if (entry) {
      window.webkit?.messageHandlers?.xedocDesktop?.postMessage({
        kind: "panelFind", panelId: entry.panelId, frameUrl: entry.url, query: "", requestId,
      });
    }
  }

  contextKey(context) {
    return context ? JSON.stringify([
      context.generation, context.workspaceId, context.projectName, context.threadId,
    ]) : null;
  }

  params(context) {
    return {
      workspaceId: context.workspaceId,
      projectName: context.projectName,
      threadId: context.threadId,
    };
  }

  sync() {
    const key = this.contextKey(this.context());
    if (key === this.key) return;
    this.key = key;
    this.actions = [];
    this.composerButtons = [];
    this.render();
    this.publish(this.context());
    this.refresh();
  }

  publish(context) {
    context?.frame.contentWindow.postMessage({
      type: "xedoc-plugin-actions", actions: this.actions, composerButtons: this.composerButtons,
    }, location.origin);
  }

  async checkTarget(current, data) {
    if (typeof data.requestId !== "string" || data.requestId.length > 128
      || typeof data.target !== "string" || !data.target || data.target.length > 4096) return;
    const key = this.contextKey(current);
    let result;
    try {
      result = await this.api("plugin/actions", { ...this.params(current), target: data.target });
    } catch (error) {
      result = { actions: [], error: error.message };
    }
    if (key !== this.contextKey(this.context())) return;
    current.frame.contentWindow.postMessage({
      type: "xedoc-plugin-checked", requestId: data.requestId, ...result,
    }, location.origin);
  }

  async composer(current, data) {
    if (typeof data.requestId !== "string" || data.requestId.length > 128) return;
    const button = this.composerButtons.find((item) => item.pluginId === data.pluginId
      && item.panelId === data.panelId && item.buttonId === data.buttonId);
    if (!button) return;
    const key = this.contextKey(current);
    const launch = JSON.stringify([key, button.pluginId, button.panelId, button.buttonId, data.target]);
    if (this.opening.has(launch)) return;
    this.opening.set(launch, key);
    try {
      const result = await this.api("plugin/composer", {
        ...this.params(current), pluginId: button.pluginId, panelId: button.panelId,
        buttonId: button.buttonId, ...(data.target === undefined ? {} : { target: data.target }),
      });
      if (key !== this.contextKey(this.context())) return;
      if (result.panel) {
        this.browserPanels.delete(result.panel.panelId);
        this.add(result.panel, key);
        this.selected.set(key, result.panel.panelId);
        this.render();
      }
      current.frame.contentWindow.postMessage({
        type: "xedoc-plugin-composer-result", requestId: data.requestId, ...result,
      }, location.origin);
    } catch (error) {
      if (key === this.contextKey(this.context())) {
        current.frame.contentWindow.postMessage({
          type: "xedoc-plugin-composer-result", requestId: data.requestId, error: error.message,
        }, location.origin);
      }
      throw error;
    } finally {
      this.opening.delete(launch);
    }
  }

  async refresh() {
    const current = this.context();
    const key = this.contextKey(current);
    if (!key || this.refreshing.has(key) || [...this.opening.values()].includes(key)) return;
    this.refreshing.add(key);
    try {
      const result = await this.api(`plugin/panels?${new URLSearchParams(this.params(current))}`);
      if (key !== this.contextKey(this.context()) || [...this.opening.values()].includes(key)) return;
      this.actions = Array.isArray(result.actions) ? result.actions : [];
      this.composerButtons = Array.isArray(result.composerButtons) ? result.composerButtons : [];
      const panels = Array.isArray(result.panels) ? result.panels : [];
      const ids = new Set(panels.map((panel) => panel.panelId));
      for (const [id, owner] of this.browserPanels) {
        if (owner === key && !ids.has(id)) this.browserPanels.delete(id);
      }
      let changed = false;
      for (const [id, entry] of this.entries) {
        if (entry.key === key && !entry.website && !ids.has(id)) {
          entry.frame.remove();
          this.entries.delete(id);
          changed = true;
        }
      }
      for (const panel of panels) {
        if (!this.browserPanels.has(panel.panelId)) changed = this.add(panel, key) || changed;
      }
      if (changed) this.render();
      this.publish(current);
    } catch {
      // Explicit open/close actions report errors; discovery retries without interrupting work.
    } finally {
      this.refreshing.delete(key);
    }
  }

  add(panel, key) {
    if (typeof panel.panelId !== "string" || typeof panel.url !== "string"
      || !panel.url.startsWith("/plugin-ui/") || panel.url.startsWith("//")) return false;
    if (this.entries.has(panel.panelId)) return false;
    const frame = document.createElement("iframe");
    frame.className = "plugin-panel-frame";
    frame.title = panel.title || "Plugin panel";
    frame.setAttribute("sandbox", "allow-scripts allow-forms allow-downloads allow-top-navigation-to-custom-protocols");
    frame.src = panel.url;
    frame.hidden = true;
    this.entries.set(panel.panelId, { ...panel, key, frame });
    this.frames.append(frame);
    this.selected.set(key, panel.panelId);
    return true;
  }

  websiteCommand(command, detail = {}) {
    const bridge = window.webkit?.messageHandlers?.xedocDesktop;
    if (!bridge) return false;
    bridge.postMessage({ kind: "website", command, ...detail });
    return true;
  }

  openEmptyWebsite() {
    const panelId = this.openWebsite("about:blank", true);
    this.entries.get(panelId)?.address.focus();
  }

  openWebsite(url, requireNative = false, options = {}) {
    const key = options.key || this.contextKey(this.context());
    if (!key || [...this.entries.values()].filter((entry) => entry.website).length >= 64) {
      if (requireNative) throw new Error("No active website panel slot is available.");
      return;
    }
    const parsed = new URL(url);
    const blank = url === "about:blank";
    if (!blank && (!["http:", "https:"].includes(parsed.protocol) || parsed.username || parsed.password)) {
      throw new Error("Only HTTP and HTTPS website URLs are allowed.");
    }
    if (requireNative && !window.webkit?.messageHandlers?.xedocDesktop) {
      throw new Error("Native website panels are unavailable in this Host GUI.");
    }
    const panelId = crypto.randomUUID();
    const frame = document.createElement("div");
    frame.className = "plugin-panel-frame website-panel";
    const toolbar = document.createElement("form");
    toolbar.className = "website-toolbar";
    const button = (label, text, command) => {
      const control = document.createElement("button");
      control.type = "button";
      control.title = label;
      control.setAttribute("aria-label", label);
      control.textContent = text;
      control.addEventListener("click", () => this.websiteCommand(command, { id: panelId }));
      toolbar.append(control);
      return control;
    };
    const back = button("Back", "‹", "back");
    const forward = button("Forward", "›", "forward");
    button("Reload website", "↻", "reload");
    const address = document.createElement("input");
    address.setAttribute("aria-label", "Website address");
    address.value = blank ? "" : url;
    address.placeholder = "Enter website address";
    address.addEventListener("click", () => address.select());
    toolbar.append(address);
    if (/\bElectron\//.test(navigator.userAgent)) {
      const onepassword = button("Open 1Password", "", "onepassword");
      const icon = document.createElement("img");
      icon.className = "onepassword-icon";
      icon.src = "/onepassword-icon.png";
      icon.alt = "";
      onepassword.append(icon);
    }
    toolbar.addEventListener("submit", (event) => {
      event.preventDefault();
      this.websiteCommand("navigate", { id: panelId, url: address.value });
    });
    const error = document.createElement("div");
    error.className = "website-error";
    error.hidden = true;
    const viewport = document.createElement("div");
    viewport.className = "website-viewport";
    frame.append(toolbar, error, viewport);
    this.entries.set(panelId, {
      panelId, title: blank ? "New tab" : parsed.hostname, url: parsed.href, key, frame, website: true,
      presentation: options.presentation || "foreground",
      address, back, forward, error, viewport,
    });
    this.frames.append(frame);
    if (options.presentation !== "background") this.selected.set(key, panelId);
    this.websiteCommand("open", { id: panelId, url: parsed.href });
    this.render();
    return panelId;
  }

  listWebsites(key = this.contextKey(this.context())) {
    return [...this.entries.values()]
      .filter((entry) => entry.website && entry.key === key)
      .map((entry) => ({
        panelId: entry.panelId,
        title: entry.title,
        url: entry.url,
        loading: entry.loading === true,
        error: entry.error.textContent || null,
        presentation: entry.presentation,
        visible: key === this.contextKey(this.context()) && !entry.frame.hidden,
      }));
  }

  getWebsite(panelId, key = this.contextKey(this.context())) {
    const entry = this.entries.get(panelId);
    if (!entry?.website || entry.key !== key) {
      throw new Error("Website panel is closed or missing.");
    }
    return entry;
  }

  setWebsitePresentation(panelId, presentation, key = this.contextKey(this.context())) {
    if (!["background", "foreground"].includes(presentation)) throw new Error("Invalid page presentation.");
    const entry = this.getWebsite(panelId, key);
    entry.presentation = presentation;
    if (presentation === "foreground") this.selected.set(key, panelId);
    this.render();
    return { panelId, presentation, visible: key === this.contextKey(this.context()) && !entry.frame.hidden };
  }

  closeWebsite(panelId, key = this.contextKey(this.context())) {
    const entry = this.getWebsite(panelId, key);
    this.websiteCommand("close", { id: panelId });
    entry.frame.remove();
    this.entries.delete(panelId);
    this.render();
    return { ok: true };
  }

  layoutWebsite() {
    const entry = this.entries.get(this.selected.get(this.key));
    const overlayOpen = [...document.querySelectorAll("dialog[open], [aria-modal='true'], [popover]")]
      .some((element) => element.matches("dialog[open], [aria-modal='true']")
        || element.matches(":popover-open"));
    const rect = entry?.website && !overlayOpen && !this.container.hidden && !entry.frame.hidden
      ? entry.viewport.getBoundingClientRect() : null;
    this.websiteCommand("layout", {
      id: rect ? entry.panelId : null,
      rect: rect ? { x: rect.x, y: rect.y, width: rect.width, height: rect.height } : null,
    });
  }

  render() {
    const nativeBrowser = !!window.webkit?.messageHandlers?.xedocDesktop;
    this.newBrowserTab.hidden = !this.key || !nativeBrowser;
    const visible = [...this.entries.values()]
      .filter((entry) => entry.key === this.key)
      .sort((left, right) => Number(left.presentation === "background") - Number(right.presentation === "background"));
    const foreground = visible.filter((entry) => entry.presentation !== "background");
    if (!foreground.some((entry) => entry.panelId === this.selected.get(this.key))) {
      this.selected.set(this.key, foreground[0]?.panelId);
    }
    const selected = this.selected.get(this.key);
    if (!foreground.length) {
      this.fullscreen.delete(this.key);
    }
    const fullscreen = this.fullscreen.has(this.key);
    document.getElementById("session-layout").classList.toggle("panel-fullscreen", fullscreen);
    for (const entry of this.entries.values()) {
      entry.frame.hidden = entry.key !== this.key || entry.presentation === "background" || entry.panelId !== selected;
    }
    this.tabs.replaceChildren();
    for (const entry of visible) {
      const tab = document.createElement("div");
      tab.className = "session-tab plugin-panel-tab";
      tab.classList.toggle("background-panel", entry.presentation === "background");
      tab.setAttribute("role", "tab");
      tab.setAttribute("aria-selected", String(entry.panelId === selected));
      tab.tabIndex = 0;
      const select = document.createElement("span");
      select.textContent = entry.title || "Plugin panel";
      select.title = entry.target || select.textContent;
      const activate = () => {
        if (this.findPanelId && this.findPanelId !== entry.panelId) this.closeFind();
        if (entry.website) entry.presentation = "foreground";
        this.selected.set(this.key, entry.panelId);
        this.render();
        this.tabs.querySelector('[aria-selected="true"]')?.focus();
      };
      tab.addEventListener("click", activate);
      tab.addEventListener("keydown", (event) => {
        if (event.target === tab && (event.key === "Enter" || event.key === " ")) {
          event.preventDefault();
          activate();
        }
      });
      const close = document.createElement("button");
      close.type = "button";
      close.className = "close-tab";
      close.textContent = "×";
      close.setAttribute("aria-label", `Close ${entry.title || "plugin panel"}`);
      close.addEventListener("click", (event) => {
        event.stopPropagation();
        this.run(async () => {
          const current = this.context();
          if (this.contextKey(current) !== entry.key) return;
          close.disabled = true;
          try {
            if (entry.website) this.websiteCommand("close", { id: entry.panelId });
            else await this.api("plugin/close", { ...this.params(current), panelId: entry.panelId });
            entry.frame.remove();
            this.entries.delete(entry.panelId);
            this.render();
            this.tabs.querySelector('[role="tab"]')?.focus();
          } finally {
            close.disabled = false;
          }
        });
      });
      const browser = document.createElement("a");
      browser.href = entry.url;
      browser.target = "_blank";
      browser.rel = "noopener noreferrer";
      browser.className = "plugin-panel-open";
      browser.textContent = "↗";
      browser.setAttribute("aria-label", `Open ${entry.title || "plugin panel"} in browser`);
      browser.addEventListener("click", (event) => {
        event.stopPropagation();
        if (entry.website) {
          event.preventDefault();
          this.websiteCommand("external", { id: entry.panelId });
        }
      });
      const expand = document.createElement("button");
      expand.type = "button";
      expand.className = "plugin-panel-expand";
      const expanded = fullscreen && entry.panelId === selected;
      expand.title = expanded ? "Restore split view" : "Expand panel";
      expand.setAttribute("aria-label", expand.title);
      expand.setAttribute("aria-pressed", String(expanded));
      expand.innerHTML = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor"
        stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"
        aria-hidden="true" focusable="false"><path d="${expanded
          ? "M8 3v5H3m13-5v5h5M8 21v-5H3m13 5v-5h5"
          : "M8 3H3v5m13-5h5v5M3 16v5h5m13-5v5h-5"}"/></svg>`;
      expand.addEventListener("click", (event) => {
        event.stopPropagation();
        if (entry.website) entry.presentation = "foreground";
        this.selected.set(this.key, entry.panelId);
        if (expanded) this.fullscreen.delete(this.key);
        else this.fullscreen.add(this.key);
        this.render();
        this.tabs.querySelector('[aria-selected="true"] .plugin-panel-expand')?.focus();
      });
      if (entry.website) {
        const presentation = document.createElement("button");
        presentation.type = "button";
        presentation.className = "plugin-panel-expand";
        const background = entry.presentation === "background";
        presentation.textContent = background ? "↑" : "↓";
        presentation.title = background ? "Bring page to foreground" : "Move page to background";
        presentation.setAttribute("aria-label", presentation.title);
        presentation.addEventListener("click", (event) => {
          event.stopPropagation();
          this.setWebsitePresentation(entry.panelId, background ? "foreground" : "background", entry.key);
        });
        tab.append(presentation);
      }
      tab.append(select, expand, browser, close);
      this.tabs.append(tab);
    }
    if (this.key && nativeBrowser) {
      const add = document.createElement("button");
      add.type = "button";
      add.className = "new-browser-tab";
      add.textContent = "＋";
      add.title = "New browser tab";
      add.setAttribute("aria-label", add.title);
      add.addEventListener("click", () => this.run(() => this.openEmptyWebsite()));
      this.tabs.append(add);
    }
    this.container.hidden = !visible.length;
    this.container.classList.toggle("background-only", visible.length > 0 && !foreground.length);
    this.frames.hidden = !foreground.length;
    this.divider.hidden = !foreground.length || fullscreen;
    this.layoutWebsite();
  }

  async open(current, data) {
    const action = this.actions.find((item) => item.pluginId === data.pluginId
      && item.panelId === data.panelId && item.handlerId === data.handlerId);
    if (!action || typeof data.target !== "string") return;
    const key = this.contextKey(current);
    const launch = JSON.stringify([key, action.pluginId, action.panelId, action.handlerId, data.target]);
    if (this.opening.has(launch)) return;
    if (data.destination !== undefined && !["xedoc", "browser"].includes(data.destination)) return;
    this.opening.set(launch, key);
    try {
      const panel = await this.api("plugin/open", {
        ...this.params(current), pluginId: action.pluginId, panelId: action.panelId,
        handlerId: action.handlerId, target: data.target,
      });
      if (data.destination === "browser") {
        if (!this.entries.has(panel.panelId)) this.browserPanels.set(panel.panelId, key);
      } else {
        this.browserPanels.delete(panel.panelId);
        this.add(panel, key);
        this.selected.set(key, panel.panelId);
        this.render();
      }
      current.frame.contentWindow.postMessage({
        type: "xedoc-plugin-result", requestId: data.requestId, url: panel.url,
      }, location.origin);
    } catch (error) {
      current.frame.contentWindow.postMessage({
        type: "xedoc-plugin-result", requestId: data.requestId, error: error.message,
      }, location.origin);
      throw error;
    } finally {
      this.opening.delete(launch);
    }
  }

  removeSession(threadId) {
    for (const [id, key] of this.browserPanels) {
      if (JSON.parse(key)[3] === threadId) this.browserPanels.delete(id);
    }
    for (const [id, entry] of this.entries) {
      if (JSON.parse(entry.key)[3] !== threadId) continue;
      if (entry.website) this.websiteCommand("close", { id });
      entry.frame.remove();
      this.entries.delete(id);
    }
    this.sync();
    this.render();
  }

  clear() {
    this.websiteCommand("clear");
    this.entries.clear();
    this.selected.clear();
    this.fullscreen.clear();
    this.browserPanels.clear();
    this.frames.replaceChildren();
    this.key = null;
    this.actions = [];
    this.render();
  }
};
