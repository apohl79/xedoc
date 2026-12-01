"use strict";
(() => {
  const byId = (id) => document.getElementById(id);
  const displayHostName = (hostname) => hostname.replace(/^([^.]+)-[0-9]+(?=\.|$)/, "$1");
  let state = null;
  let selectedWorkspace = null;
  let selectedProject = null;
  let projectSource = "create";
  let chooseDirectory = null;
  let activeThread = null;
  const savedViewKey = "xedoc-host-view-v1";
  const savedViews = new Map();
  let pendingView = (() => {
    try {
      const view = JSON.parse(sessionStorage.getItem(savedViewKey) || "null");
      return view && typeof view === "object" ? view : null;
    } catch {
      return null;
    }
  })();
  let projectRequest = 0;
  let sessionRequest = 0;
  let terminalReveals = 0;
  let pendingSessionList = null;
  let projectViewRequest = 0;
  let accountGeneration = 0;
  let hostDiscoveryGeneration = 0;
  let settingsRequest = 0;
  let discoverySetting = null;
  let bridgeSetting = null;
  const sessionFrames = new Map();
  const openedSessions = new Map();
  function hideSessionFrame(frame) {
    if (!frame.hidden) {
      frame.contentWindow?.postMessage({ type: "xedoc-session-hidden" }, location.origin);
    }
    frame.hidden = true;
  }
  function hideSessionFrames() {
    sessionFrames.forEach(hideSessionFrame);
  }
  function showOnlySessionFrame(activeFrame) {
    sessionFrames.forEach((frame) => {
      if (frame === activeFrame) frame.hidden = false;
      else hideSessionFrame(frame);
    });
  }
  const projectCache = new Map();
  const projectPinCache = new Map();
  const sessionCache = new Map();
  const sessionTabOrders = new Map();
  const sessionRebindings = new WeakMap();
  const projectActivityLoaded = new Set();
  const projectActivityRefreshAt = new Map();
  const activity = new window.XedocHostActivity();
  const updates = new window.XedocHostUpdates(api);
  const pluginPanels = new window.XedocPluginPanels(api, () => {
    const session = openedSessions.get(activeThread);
    const frame = sessionFrames.get(activeThread);
    if (!state || !session || !frame || frame.hidden
      || byId("session-view").hidden || byId("session-workspace").hidden
      || session.workspaceId !== selectedWorkspace || session.projectName !== selectedProject) return null;
    return {
      generation: accountGeneration, workspaceId: selectedWorkspace,
      projectName: selectedProject, threadId: activeThread, frame,
    };
  }, run);
  new window.XedocBrowserAutomation(api, pluginPanels, {
    contexts: () => !state ? [] : [...openedSessions.values()].map((session) => ({
      ...session, generation: accountGeneration,
    })),
  });
  const terminals = new window.XedocHostTerminals(api, {
    run,
    current: () => ({ workspaceId: selectedWorkspace, projectName: selectedProject }),
    reveal() {
      byId("session-menu").hidePopover();
      sessionRequest++;
      terminalReveals++;
      hideSessionFrames();
      document.querySelectorAll("#sessions .session-tab:not(.terminal-tab)").forEach((tab) => {
        tab.setAttribute("aria-selected", "false");
      });
      byId("session-view").hidden = false;
      byId("session-loading").hidden = true;
      byId("session-empty").hidden = true;
    },
    closed() {
      if (pendingSessionList?.()) {
        byId("session-view").hidden = true;
        byId("session-empty").hidden = false;
        return;
      }
      if (activeThread) {
        run(() => openSession(activeThread));
        return;
      }
      byId("session-view").hidden = true;
      byId("session-empty").hidden = Boolean(
        byId("sessions").querySelector(".session-tab:not(.terminal-tab)"),
      );
    },
  });
  let refreshingRestartState = false;
  let sidebarLocked = (() => {
    try {
      const saved = localStorage.getItem("xedoc-host-sidebar-locked-v2");
      return saved === null || saved === "true";
    } catch {
      return true;
    }
  })();

  function markActiveSessionVisited() {
    if (document.visibilityState !== "visible" || !activeThread) return;
    const frame = sessionFrames.get(activeThread);
    if (frame && !frame.hidden) activity.markVisited(activeThread);
  }

  function refreshVisibleActivity() {
    markActiveSessionVisited();
    activity.markVisible();
  }

  function updateSessionTitle(threadId, title) {
    if (typeof title !== "string" || !title.trim()) return;
    const normalizedTitle = title.trim();
    const session = openedSessions.get(threadId);
    if (session) {
      session.title = normalizedTitle;
      const cachedSessions = sessionCache.get(
        projectSessionKey(session.workspaceId, session.projectName),
      );
      const cachedSession = cachedSessions?.find((item) => item.threadId === threadId);
      if (cachedSession) cachedSession.title = normalizedTitle;
    }
    const tab = [...byId("sessions").children].find(
      (item) => item.dataset.threadId === threadId,
    );
    if (tab) {
      tab.title = normalizedTitle;
      const label = tab.querySelector(".session-title");
      if (label) {
        if (label.textContent !== normalizedTitle) byId("session-menu").hidePopover();
        label.textContent = normalizedTitle;
      }
      const close = tab.querySelector(".close-tab");
      if (close) close.setAttribute("aria-label", `Close ${normalizedTitle}`);
    }
    const frame = sessionFrames.get(threadId);
    if (frame) frame.title = normalizedTitle;
  }

  window.addEventListener("message", async (event) => {
    if (event.origin !== location.origin || event.data?.type !== "xedoc-session-activity") return;
    const entry = [...sessionFrames].find(([, frame]) => frame.contentWindow === event.source);
    if (!entry || entry[1].dataset.closing) return;
    let [threadId] = entry;
    let session = openedSessions.get(threadId);
    if (!session) return;
    let title = event.data.title;
    const primaryThreadId = event.data.primaryThreadId;
    if (typeof primaryThreadId === "string" && primaryThreadId && primaryThreadId !== threadId) {
      const frame = entry[1];
      const pending = sessionRebindings.get(frame) || Promise.resolve();
      const next = pending.then(() => rebindSession(frame, primaryThreadId))
        .catch((error) => notice(error.message));
      sessionRebindings.set(frame, next);
      await next;
      if (sessionFrames.get(primaryThreadId) !== frame) return;
      threadId = primaryThreadId;
      session = openedSessions.get(threadId);
      if (!session) return;
      title ||= threadId;
    }
    updateSessionTitle(threadId, title);
    const needsInput = Boolean(event.data.needsInput);
    activity.observe({
      threadId,
      status: event.data.turnActive || needsInput ? "active" : "idle",
      needsInput,
    }, session.workspaceId, session.projectName, "live");
    if (activeThread === threadId) markActiveSessionVisited();
    activity.paint();
  });

  async function rebindSession(frame, threadId) {
    const entry = [...sessionFrames].find(([, item]) => item === frame);
    if (!entry || entry[0] === threadId) return;
    const previousThreadId = entry[0];
    const session = openedSessions.get(previousThreadId);
    const generation = accountGeneration;
    const token = new URL(frame.src).hash.slice(1);
    await api("session/rebind", {
      workspaceId: session.workspaceId, projectName: session.projectName,
      threadId, token: new URLSearchParams(token).get("capability"),
    });
    if (generation !== accountGeneration || sessionFrames.get(previousThreadId) !== frame) return;
    sessionRequest++;
    projectViewRequest++;
    const selected = activeThread === previousThreadId || activeThread === threadId;
    const duplicate = sessionFrames.get(threadId);
    if (duplicate && duplicate !== frame) duplicate.remove();
    sessionFrames.delete(previousThreadId);
    sessionFrames.set(threadId, frame);
    openedSessions.delete(previousThreadId);
    openedSessions.set(threadId, { ...session, threadId });
    pluginPanels.removeSession(previousThreadId);
    pluginPanels.removeSession(threadId);
    activity.releaseLive(previousThreadId);
    activity.releaseLive(threadId);
    const key = projectSessionKey(session.workspaceId, session.projectName);
    const order = sessionTabOrders.get(key) || [];
    sessionTabOrders.set(key, order.filter((id) => id !== threadId)
      .map((id) => id === previousThreadId ? threadId : id));
    const cached = sessionCache.get(key);
    if (cached) sessionCache.set(key, cached.filter((item) => item.threadId !== threadId)
      .map((item) => item.threadId === previousThreadId ? { ...item, threadId } : item));
    if (selected) activeThread = threadId;
    if (session.workspaceId === selectedWorkspace && session.projectName === selectedProject) {
      applyProjectSessions(sessionCache.get(key) || []);
      if (selected && !terminals.active) {
        frame.hidden = false;
        byId("session-loading").hidden = true;
        focusSessionPrompt(frame);
      }
    }
    activity.paint();
    saveView();
  }
  document.addEventListener("visibilitychange", refreshVisibleActivity);
  window.addEventListener("focus", refreshVisibleActivity);
  function saveView() {
    if (!state) return;
    const view = {
      username: state.account.username,
      workspaceId: selectedWorkspace,
      projectName: selectedProject,
      threadId: activeThread,
    };
    const workspaceKey = projectCacheKey(selectedWorkspace);
    const projectKey = selectedProject
      ? projectSessionKey(selectedWorkspace, selectedProject) : null;
    if (selectedWorkspace) savedViews.set(workspaceKey, view);
    if (projectKey) savedViews.set(projectKey, view);
    try {
      const encoded = JSON.stringify(view);
      if (selectedWorkspace) localStorage.setItem(`${savedViewKey}:workspace:${workspaceKey}`, encoded);
      if (projectKey) localStorage.setItem(`${savedViewKey}:project:${projectKey}`, encoded);
      localStorage.setItem(`${savedViewKey}:${state.account.username}`, encoded);
      sessionStorage.setItem(savedViewKey, encoded);
    } catch {
      // Keep navigation usable when browser storage is unavailable.
    }
    if (Object.values(view).every((value) => value === null
      || (typeof value === "string" && value.length <= 1024))) {
      window.dispatchEvent(new CustomEvent("xedoc-host-view", { detail: view }));
    }
  }
  function workspaceView(workspaceId, projectName = null) {
    const key = projectName === null
      ? projectCacheKey(workspaceId) : projectSessionKey(workspaceId, projectName);
    const scope = projectName === null ? "workspace" : "project";
    let view = savedViews.get(key);
    try {
      view ||= JSON.parse(localStorage.getItem(`${savedViewKey}:${scope}:${key}`) || "null");
    } catch {
      // The in-memory view remains available when browser storage is unavailable.
    }
    return view?.username === state.account.username && view.workspaceId === workspaceId
      && (projectName === null || view.projectName === projectName)
      && (view.projectName === null || typeof view.projectName === "string")
      && (view.threadId === null || typeof view.threadId === "string") ? view : null;
  }
  window.addEventListener("pagehide", saveView);

  function projectPins(username = state?.account?.username, workspaceId = selectedWorkspace) {
    if (!username || !workspaceId) return [];
    return projectPinCache.get(projectCacheKey(workspaceId, username)) || [];
  }

  function storeProjectPins(workspaceId, username, pins) {
    projectPinCache.set(projectCacheKey(workspaceId, username), Array.isArray(pins) ? pins : []);
    // Pins used to live in per-origin localStorage; move them to the host once.
    const legacyKey = `xedoc-pins:${username}:${workspaceId}`;
    let legacy;
    try {
      legacy = JSON.parse(localStorage.getItem(legacyKey));
    } catch {}
    if (!Array.isArray(legacy)) {
      localStorage.removeItem(legacyKey);
      return;
    }
    void (async () => {
      for (const name of legacy) {
        if (state?.account?.username !== username) return;
        if (typeof name !== "string" || projectPins(username, workspaceId).includes(name)) continue;
        await setProjectPin(workspaceId, username, name, true);
      }
      localStorage.removeItem(legacyKey);
    })().catch((error) => notice(error.message));
  }

  async function setProjectPin(workspaceId, username, projectName, pinned) {
    const result = await api("project/pin", { workspaceId, projectName, pinned });
    if (state?.account?.username !== username) return;
    projectPinCache.set(projectCacheKey(workspaceId, username), result.pins || []);
    if (selectedWorkspace === workspaceId) {
      applyProjectPinOrder(projectCache.get(projectCacheKey(workspaceId, username)) || []);
    }
  }

  function applyProjectFilter() {
    const query = byId("project-search").value.trim().toLowerCase();
    const rows = [...byId("projects").children].filter((row) =>
      row.querySelector(".project"));
    let visible = 0;
    for (const row of rows) {
      const matches = row.querySelector(".project").dataset.name.toLowerCase().includes(query);
      row.hidden = !matches;
      if (matches) visible++;
    }
    byId("project-search-empty").hidden = !query || rows.length === 0 || visible > 0;
  }

  function applyProjectPinOrder(projects) {
    const pins = new Set(projectPins());
    const rows = new Map([...byId("projects").children].map((row) => {
      const project = row.querySelector(".project");
      return [project?.dataset.name, row];
    }));
    for (const [name, row] of rows) {
      const pin = row.querySelector(".project-pin");
      if (!pin) continue;
      const pinned = pins.has(name);
      pin.textContent = pinned ? "★" : "☆";
      pin.title = `${pinned ? "Unpin" : "Pin"} ${row.querySelector(".project-label").textContent}`;
      pin.setAttribute("aria-label", pin.title);
      pin.setAttribute("aria-pressed", String(pinned));
    }
    const sorted = [...projects].sort((left, right) =>
      Number(pins.has(right.name)) - Number(pins.has(left.name))
      || (right.updatedAt || 0) - (left.updatedAt || 0)
      || left.name.localeCompare(right.name));
    for (const project of sorted) {
      const row = rows.get(project.name);
      if (row) byId("projects").append(row);
    }
    activity.paint();
  }

  function setSidebarOpen(open) {
    if (!open && byId("navigation").matches(":popover-open")) return;
    const hostView = byId("host-view");
    hostView.classList.toggle("sidebar-open", open);
    hostView.classList.toggle("sidebar-hidden", !sidebarLocked);
    byId("sidebar-toggle").setAttribute("aria-expanded", String(open));
  }

  function setSidebarLocked(locked) {
    sidebarLocked = locked;
    try {
      localStorage.setItem("xedoc-host-sidebar-locked-v2", String(locked));
    } catch {
      // Keep the current session usable when browser storage is unavailable.
    }
    const toggle = byId("sidebar-toggle");
    toggle.title = locked ? "Hide sidebar" : "Keep sidebar visible";
    toggle.setAttribute("aria-label", toggle.title);
    setSidebarOpen(locked);
  }

  byId("sidebar-toggle").addEventListener("pointerenter", () => setSidebarOpen(true));
  byId("sidebar-toggle").addEventListener("click", () => setSidebarLocked(!sidebarLocked));
  byId("sidebar").addEventListener("pointerleave", () => {
    if (!sidebarLocked) setSidebarOpen(false);
  });
  byId("sidebar").addEventListener("focusin", () => setSidebarOpen(true));
  byId("sidebar").addEventListener("focusout", (event) => {
    if (!sidebarLocked && !byId("sidebar").contains(event.relatedTarget)
      && !byId("sidebar").matches(":hover")) setSidebarOpen(false);
  });
  byId("navigation").addEventListener("toggle", (event) => {
    if (event.newState === "closed" && !sidebarLocked
      && !byId("sidebar").contains(document.activeElement)
      && !byId("sidebar").matches(":hover")) setSidebarOpen(false);
  });

  function notice(message = "") {
    byId("notice").textContent = message;
    byId("notice").hidden = !message;
  }

  async function api(path, body) {
    const response = await fetch(`/api/${path}`, body === undefined ? {} : {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const result = await response.json();
    if (response.status === 401) showPairingRequired();
    if (!response.ok) {
      throw Object.assign(new Error(result.error || "Request failed"), { status: response.status });
    }
    return result;
  }

  async function showDiscoveredHosts() {
    const dialog = byId("hosts-dialog");
    const status = byId("hosts-status");
    const list = byId("discovered-hosts");
    const request = ++hostDiscoveryGeneration;
    list.replaceChildren();
    status.className = "loading loading-row";
    status.textContent = "Loading paired hosts…";
    status.hidden = false;
    byId("host-name-button").setAttribute("aria-expanded", "true");
    dialog.showModal();
    try {
      const result = await api("hosts/discover");
      if (!dialog.open || request !== hostDiscoveryGeneration) return;
      const links = [];
      for (const host of result.hosts || []) {
        if (typeof host.hostname !== "string" || typeof host.origin !== "string") continue;
        let url;
        try {
          url = new URL(host.origin);
        } catch {
          continue;
        }
        if (url.protocol !== "https:" || !url.hostname || url.username || url.password
          || url.pathname !== "/" || url.search || url.hash) continue;
        const link = document.createElement("a");
        link.className = "host-candidate";
        link.href = url.href;
        link.target = "_blank";
        link.rel = "noopener noreferrer";
        link.append(text("strong", displayHostName(host.hostname)), text("small", url.host));
        link.addEventListener("click", () => dialog.close());
        links.push(link);
      }
      list.replaceChildren(...links);
      status.className = "muted";
      status.textContent = links.length
        ? "Choose a host to open it in a new tab."
        : "No paired Xedoc hosts found.";
      status.hidden = false;
    } catch (error) {
      if (!dialog.open || request !== hostDiscoveryGeneration) return;
      status.className = "muted";
      status.textContent = error.message || "Host discovery failed.";
    }
  }

  function query(path, values) {
    const params = new URLSearchParams(values);
    return `${path}?${params.toString()}`;
  }

  function projectCacheKey(workspaceId, username = state?.account?.username) {
    return username ? JSON.stringify([username, workspaceId]) : null;
  }

  function projectSessionKey(workspaceId, projectName, username = state?.account?.username) {
    return username ? JSON.stringify([username, workspaceId, projectName]) : null;
  }

  function showPairingRequired() {
    byId("session-menu").hidePopover();
    accountGeneration++;
    projectViewRequest++;
    state = null;
    updates.setAccount(null);
    activeThread = null;
    selectedWorkspace = null;
    selectedProject = null;
    projectRequest++;
    sessionRequest++;
    activity.setAccount(null);
    hideSessionFrames();
    sessionFrames.clear();
    openedSessions.clear();
    projectCache.clear();
    projectPinCache.clear();
    sessionCache.clear();
    sessionTabOrders.clear();
    savedViews.clear();
    projectActivityLoaded.clear();
    projectActivityRefreshAt.clear();
    terminals.clear();
    byId("session-frames").replaceChildren();
    pluginPanels.clear();
    byId("host-view").hidden = true;
    byId("host-actions-button").hidden = true;
    byId("access-view").hidden = false;
    byId("access-view").firstElementChild.textContent = "Reconnect to this host from your paired device.";
    document.querySelectorAll("dialog[open]").forEach((dialog) => dialog.close());
  }

  function text(tag, value, className = "") {
    const element = document.createElement(tag);
    element.textContent = value == null ? "" : String(value);
    element.className = className;
    return element;
  }

  function button(label, action) {
    const element = text("button", label);
    element.type = "button";
    element.addEventListener("click", () => run(action));
    return element;
  }

  function iconButton(label, paths, action) {
    const element = button("", action);
    element.className = "icon-button";
    element.title = label;
    element.setAttribute("aria-label", label);
    const icon = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    icon.setAttribute("viewBox", "0 0 24 24");
    icon.setAttribute("aria-hidden", "true");
    icon.setAttribute("focusable", "false");
    for (const pathData of paths) {
      const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
      path.setAttribute("d", pathData);
      icon.append(path);
    }
    element.append(icon);
    return element;
  }

  async function run(action) {
    try {
      notice();
      await action();
    } catch (error) {
      notice(error.message);
    }
  }

  function row(title, subtitle) {
    const element = text("div", "", "row");
    const content = text("div", "");
    content.append(text("strong", title));
    if (subtitle) content.append(text("small", subtitle));
    element.append(content);
    return element;
  }

  async function refresh() {
    const restore = state === null;
    state = await api("state");
    let restoredView = pendingView;
    pendingView = null;
    try {
      if (restore && restoredView?.username !== state.account.username) {
        restoredView = JSON.parse(localStorage.getItem(`${savedViewKey}:${state.account.username}`) || "null");
      }
      sessionStorage.removeItem(savedViewKey);
    } catch {
      // Keep the current view usable when browser storage is unavailable.
    }
    if (restoredView?.username === state.account.username) {
      selectedWorkspace = restoredView.workspaceId;
      selectedProject = restoredView.projectName;
      activeThread = restoredView.threadId;
    }
    const hostname = displayHostName(state.hostname || "Host");
    document.title = `Xedoc - ${hostname}`;
    byId("host-name-button").textContent = hostname;
    byId("host-name-button").title = `Discover Xedoc hosts from ${hostname}`;
    byId("host-name-button").setAttribute("aria-label", `Discover Xedoc hosts from ${hostname}`);
    byId("host-name-button").hidden = false;
    activity.setAccount(state.account.username);
    byId("access-view").hidden = true;
    byId("host-view").hidden = false;
    setSidebarLocked(sidebarLocked);
    byId("host-actions-button").hidden = false;
    const admin = state.account.role === "admin";
    updates.setAccount(state.account);
    byId("instant-chat").hidden = !admin;
    byId("add-workspace").hidden = !admin;
    if (!state.workspaces.some((entry) => entry.workspaceId === selectedWorkspace)) {
      selectedWorkspace = state.workspaces[0]?.workspaceId || null;
      selectedProject = null;
      activeThread = null;
    }
    byId("workspaces").replaceChildren(...state.workspaces.map((entry) => {
      const row = text("div", "", "workspace-row");
      const element = button("", async () => {
        saveView();
        const view = workspaceView(entry.workspaceId);
        selectedWorkspace = entry.workspaceId;
        selectedProject = view?.projectName || null;
        activeThread = view?.threadId || null;
        sessionRequest++;
        await renderWorkspace();
      });
      element.className = `workspace${entry.external ? " external-workspace" : ""}${selectedWorkspace === entry.workspaceId ? " selected" : ""}`;
      element.dataset.id = entry.workspaceId;
      element.append(text("span", entry.label || entry.workspaceId, "workspace-label"));
      activity.attach(element, entry.workspaceId, "");
      const remove = document.createElement("button");
      remove.type = "button";
      remove.className = "workspace-remove";
      remove.title = `Remove ${entry.workspaceId}`;
      remove.setAttribute("aria-label", remove.title);
      remove.hidden = !admin || entry.external;
      const icon = document.createElementNS("http://www.w3.org/2000/svg", "svg");
      icon.setAttribute("viewBox", "0 0 20 20");
      icon.setAttribute("fill", "none");
      icon.setAttribute("stroke", "currentColor");
      icon.setAttribute("stroke-width", "1.6");
      icon.setAttribute("stroke-linecap", "round");
      icon.setAttribute("stroke-linejoin", "round");
      icon.setAttribute("aria-hidden", "true");
      const bin = document.createElementNS("http://www.w3.org/2000/svg", "path");
      bin.setAttribute("d", "M3.5 5.5h13M8 5.5V3.8h4v1.7m3.2 0-.8 10.7H5.6L4.8 5.5m3.4 3v4.7m3.6-4.7v4.7");
      icon.append(bin);
      remove.append(icon);
      remove.addEventListener("click", (event) => {
        event.stopPropagation();
        run(async () => {
          if (!confirm(`Remove workspace “${entry.workspaceId}”? Its directories will not be deleted.`)) return;
          await api("workspace/remove", { workspaceId: entry.workspaceId });
          projectCache.clear();
          projectActivityLoaded.clear();
          projectActivityRefreshAt.clear();
          if (selectedWorkspace === entry.workspaceId) {
            selectedWorkspace = null;
            selectedProject = null;
            activeThread = null;
          }
          await refresh();
        });
      });
      row.append(element, remove);
      return row;
    }));
    if (state.restartRequired) {
      notice("Workspace configuration saved. The broker will restart automatically after active turns finish. Open terminals will close.");
    }
    void refreshWorkspaceActivity().catch(() => {});
    await terminals.sync().catch((error) => notice(error.message));
    await renderWorkspace();
    window.dispatchEvent(new CustomEvent("xedoc-host-ready", {
      detail: { username: state.account.username },
    }));
  }

  async function refreshWorkspaceActivity() {
    const generation = accountGeneration;
    const result = await api("activity");
    if (!state || generation !== accountGeneration) return;
    activity.observeWorkspaces(result.workspaces || []);
    markActiveSessionVisited();
  }

  function applyProjectActivity(workspaceId, projects) {
    const key = projectCacheKey(workspaceId);
    if (!key) return;
    const previous = projectCache.get(key) || [];
    const changed = previous.length !== projects.length
      || previous.some((project) => !projects.some((item) => item.name === project.name));
    projectCache.set(key, projects);
    projectActivityLoaded.add(key);
    projectActivityRefreshAt.set(key, Date.now());
    activity.observeProjects(projects, workspaceId);
    if (workspaceId !== selectedWorkspace) return;
    markActiveSessionVisited();
    if (changed) {
      void renderWorkspace().catch((error) => notice(error.message));
      return;
    }
    applyProjectPinOrder(projects);
  }

  async function refreshProjectActivity(workspaceId, force = false) {
    const username = state?.account?.username;
    const generation = accountGeneration;
    const key = projectCacheKey(workspaceId, username);
    if (!key || (!force && projectActivityLoaded.has(key))) return;
    const result = await api(
      `projects?workspaceId=${encodeURIComponent(workspaceId)}&activity=1`
    );
    if (generation !== accountGeneration || state?.account?.username !== username) return;
    storeProjectPins(workspaceId, username, result.pins);
    applyProjectActivity(workspaceId, result.projects || []);
  }

  async function refreshProjectSessions() {
    const workspaceId = selectedWorkspace;
    const projectName = selectedProject;
    const generation = accountGeneration;
    const viewRequest = projectViewRequest;
    const request = sessionRequest;
    if (!workspaceId || !projectName || pendingSessionList?.()) return;
    const result = await api(query("project/sessions", { workspaceId, projectName }));
    if (!state || generation !== accountGeneration || viewRequest !== projectViewRequest
      || request !== sessionRequest || workspaceId !== selectedWorkspace
      || projectName !== selectedProject) return;
    const sessions = result.sessions || [];
    sessionCache.set(projectSessionKey(workspaceId, projectName), sessions);
    const tabs = byId("sessions");
    const visible = new Set([...tabs.children].map((tab) => tab.dataset.threadId));
    const terminalTab = tabs.querySelector(".terminal-tab");
    for (const session of projectSessions(sessions)) {
      if (!visible.has(session.threadId)) {
        tabs.insertBefore(sessionTab(session), terminalTab);
        visible.add(session.threadId);
      }
    }
    if (!sessions.length) return;
    byId("session-empty").hidden = true;
    activity.paint();
    if (!activeThread && !terminals.active) await openSession(sessions[0].threadId);
  }

  async function refreshRestartState() {
    if (refreshingRestartState) return;
    refreshingRestartState = true;
    const previous = state;
    try {
      state = await api("state");
      if (previous?.instanceId && previous.instanceId !== state.instanceId) {
        const generation = accountGeneration;
        for (const [threadId, frame] of sessionFrames) {
          const session = openedSessions.get(threadId);
          if (!session) continue;
          const result = await api("session/gui", {
            workspaceId: session.workspaceId,
            projectName: session.projectName,
            threadId,
          });
          if (generation !== accountGeneration) return;
          if (sessionFrames.get(threadId) === frame) frame.src = result.guiUrl;
        }
      }
      await refreshWorkspaceActivity();
      const workspaceId = selectedWorkspace;
      const key = projectCacheKey(workspaceId);
      if (
        key
        && projectActivityLoaded.has(key)
        && Date.now() - (projectActivityRefreshAt.get(key) || 0) >= (
          state.workspaces.find((entry) => entry.workspaceId === workspaceId)?.external
            ? 10_000 : 30_000
        )
      ) {
        await refreshProjectActivity(workspaceId, true);
        if (workspaceId === selectedWorkspace && state) {
          activity.markVisible();
        }
      }
      await refreshProjectSessions();
      if (previous?.restartRequired && !state.restartRequired) {
        notice("Workspace configuration saved. The broker restarted automatically.");
        window.setTimeout(() => {
          if (state && !state.restartRequired) notice();
        }, 4000);
      }
    } catch {
      if (state && previous?.instanceId) state.instanceId = previous.instanceId;
      // The broker briefly drops the connection while restarting.
    } finally {
      refreshingRestartState = false;
    }
  }

  async function renderWorkspace() {
    saveView();
    byId("session-menu").hidePopover();
    projectViewRequest++;
    hideSessionFrames();
    terminals.hideOutside(selectedWorkspace, selectedProject);
    const entry = state.workspaces.find((workspace) => workspace.workspaceId === selectedWorkspace);
    byId("new-project").title = entry?.external ? "Open folder" : "Add project";
    byId("new-project").setAttribute("aria-label", byId("new-project").title);
    byId("host-view").classList.toggle("has-project", Boolean(entry && selectedProject));
    byId("new-project").hidden = !entry;
    byId("project-empty").hidden = Boolean(entry && selectedProject);
    byId("session-workspace").hidden = !entry || !selectedProject;
    document.querySelectorAll(".workspace").forEach((element) => {
      element.classList.toggle("selected", element.dataset.id === selectedWorkspace);
    });
    const request = ++projectRequest;
    const username = state.account.username;
    const generation = accountGeneration;
    const cacheKey = projectCacheKey(selectedWorkspace, username);
    const cachedProjects = projectCache.get(cacheKey);
    if (!entry) {
      byId("projects").replaceChildren();
      applyProjectFilter();
      byId("session-workspace").hidden = true;
      byId("project-empty").textContent = "No workspaces are assigned to this account.";
      byId("project-empty").hidden = false;
      return;
    }
    byId("project-empty").textContent = "Select a project to view its sessions.";
    let workspaceProjects = cachedProjects;
    if (!workspaceProjects) {
      byId("projects").replaceChildren(text("div", "Loading projects…", "loading loading-row"));
      applyProjectFilter();
      byId("project-empty").classList.add("loading");
      byId("project-empty").textContent = "Loading projects…";
      byId("project-empty").hidden = false;
      try {
        const result = await api(
          `projects?workspaceId=${encodeURIComponent(selectedWorkspace)}`
        );
        if (
          request !== projectRequest
          || generation !== accountGeneration
          || state?.account?.username !== username
        ) return;
        workspaceProjects = result.projects || [];
        projectCache.set(cacheKey, workspaceProjects);
        storeProjectPins(selectedWorkspace, username, result.pins);
      } catch (error) {
        if (request === projectRequest) {
          byId("project-empty").textContent = "Could not load projects.";
        }
        throw error;
      } finally {
        if (
          request === projectRequest
          && generation === accountGeneration
          && state?.account?.username === username
        ) byId("project-empty").classList.remove("loading");
      }
    }
    if (
      request !== projectRequest
      || generation !== accountGeneration
      || state?.account?.username !== username
    ) return;
    byId("project-empty").textContent = "Select a project to view its sessions.";
    const pins = new Set(projectPins());
    const projects = [...workspaceProjects].sort((left, right) =>
      Number(pins.has(right.name)) - Number(pins.has(left.name))
      || (right.updatedAt || 0) - (left.updatedAt || 0)
      || left.name.localeCompare(right.name));
    byId("projects").replaceChildren();
    if (!projects.some((project) => project.name === selectedProject)) {
      selectedProject = projects[0]?.name || null;
      activeThread = null;
    }
    byId("host-view").classList.toggle("has-project", Boolean(selectedProject));
    byId("projects").replaceChildren(...projects.map((project) => {
      const element = button("", async () => {
        if (selectedProject !== project.name) {
          saveView();
          hideSessionFrames();
          activeThread = workspaceView(selectedWorkspace, project.name)?.threadId || null;
        }
        selectedProject = project.name;
        document.querySelectorAll(".project").forEach((item) => {
          item.classList.toggle("selected", item.dataset.name === selectedProject);
        });
        byId("host-view").classList.add("has-project");
        await renderProject(project);
      });
      element.className = `project${selectedProject === project.name ? " selected" : ""}`;
      element.title = project.path;
      element.dataset.name = project.name;
      element.append(text("span", project.label || project.name, "project-label"));
      activity.attach(element, selectedWorkspace, project.name);
      const username = state.account.username;
      const workspaceId = selectedWorkspace;
      const pin = button(pins.has(project.name) ? "★" : "☆", () => {
        const pinned = !projectPins(username, workspaceId).includes(project.name);
        void setProjectPin(workspaceId, username, project.name, pinned)
          .catch((error) => notice(error.message));
      });
      pin.className = "project-pin";
      pin.title = `${pins.has(project.name) ? "Unpin" : "Pin"} ${project.label || project.name}`;
      pin.setAttribute("aria-label", pin.title);
      pin.setAttribute("aria-pressed", String(pins.has(project.name)));
      const row = text("div", "", "project-row");
      row.append(element, pin);
      return row;
    }));
    applyProjectFilter();
    activity.paint();
    if (!projects.length) {
      byId("projects").append(text("p", "No projects yet.", "muted"));
      byId("project-empty").textContent = entry.external
        ? "Choose a folder to start a session."
        : "Create a project directory to start a session.";
      byId("project-empty").hidden = false;
      byId("session-workspace").hidden = true;
      if (entry.external && request === projectRequest && !projectActivityLoaded.has(cacheKey)) {
        void refreshProjectActivity(selectedWorkspace).catch(() => {});
      }
      return;
    }
    if (request === projectRequest && !projectActivityLoaded.has(cacheKey)) {
      void refreshProjectActivity(selectedWorkspace).catch(() => {});
    }
    if (selectedProject) {
      const project = projects.find((item) => item.name === selectedProject);
      if (project) await renderProject(project);
    }
  }

  async function renderProject(project) {
    saveView();
    byId("session-menu").hidePopover();
    const workspaceId = selectedWorkspace;
    const projectName = selectedProject;
    const request = ++sessionRequest;
    const reveals = terminalReveals;
    const viewRequest = ++projectViewRequest;
    const username = state.account.username;
    const generation = accountGeneration;
    const isCurrentView = () => (
      viewRequest === projectViewRequest
      && generation === accountGeneration
      && state?.account?.username === username
      && workspaceId === selectedWorkspace
      && projectName === selectedProject
    );
    if (!project || !workspaceId || !projectName) return;
    terminals.hideOutside(workspaceId, projectName);
    byId("project-empty").hidden = true;
    byId("session-workspace").hidden = false;
    const key = projectSessionKey(workspaceId, projectName, username);
    const cachedSessions = sessionCache.get(key);
    if (cachedSessions) {
      const threadId = applyProjectSessions(cachedSessions);
      if (terminals.active) {
        byId("session-view").hidden = false;
      } else if (threadId) {
        byId("session-view").hidden = false;
        void openSession(threadId).catch((error) => notice(error.message));
      } else {
        hideSessionFrames();
        byId("session-view").hidden = true;
      }
      api(query("project/sessions", { workspaceId, projectName }))
        .then((response) => {
          if (!isCurrentView()) return;
          sessionCache.set(key, response.sessions || []);
          const previousThread = activeThread;
          const threadId = applyProjectSessions(response.sessions || []);
          if (threadId !== previousThread && !terminals.active) {
            if (threadId) {
              byId("session-view").hidden = false;
              void openSession(threadId).catch((error) => notice(error.message));
            } else {
              byId("session-view").hidden = true;
              hideSessionFrames();
            }
          }
        })
        .catch(() => {});
      return;
    }
    terminals.hideAll();
    byId("sessions").replaceChildren();
    byId("session-empty").classList.add("loading");
    byId("session-empty").textContent = "Loading sessions…";
    byId("session-empty").hidden = false;
    byId("session-view").hidden = true;
    const accepts = () => (
      isCurrentView() && request + terminalReveals - reveals === sessionRequest
    );
    pendingSessionList = accepts;
    try {
      const response = await api(query("project/sessions", {
        workspaceId,
        projectName,
      }));
      if (!accepts()) return;
      sessionCache.set(key, response.sessions || []);
      const threadId = applyProjectSessions(response.sessions || []);
      if (terminals.active) return;
      if (threadId) {
        byId("session-view").hidden = false;
        await openSession(threadId);
      } else {
        hideSessionFrames();
      }
    } catch (error) {
      if (isCurrentView() && byId("session-empty").classList.contains("loading")) {
        byId("session-empty").textContent = "Could not load sessions.";
        byId("session-empty").hidden = terminals.active !== null;
      }
      throw error;
    } finally {
      if (pendingSessionList === accepts) pendingSessionList = null;
      if (isCurrentView()) byId("session-empty").classList.remove("loading");
    }
  }

  function applyProjectSessions(items) {
    byId("session-menu").hidePopover();
    const sessions = projectSessions(items);
    if (!sessions.some((session) => session.threadId === activeThread)) {
      activeThread = sessions[0]?.threadId || null;
    }
    byId("sessions").replaceChildren(
      ...sessions.map((session) => sessionTab(session)),
      ...terminals.tabsFor(selectedWorkspace, selectedProject),
    );
    byId("session-empty").classList.remove("loading");
    byId("session-empty").textContent = sessions.length
      ? ""
      : "No recent sessions. Start a new session or resume one.";
    byId("session-empty").hidden = sessions.length > 0 || terminals.active !== null;
    activity.paint();
    saveView();
    return activeThread;
  }

  function sessionTab(session) {
    const key = projectSessionKey(selectedWorkspace, selectedProject);
    const order = sessionTabOrders.get(key) || [];
    if (!order.includes(session.threadId)) order.push(session.threadId);
    sessionTabOrders.set(key, order);
    const element = document.createElement("div");
    element.className = "session-tab";
    element.dataset.threadId = session.threadId;
    element.setAttribute("role", "tab");
    element.setAttribute(
      "aria-selected", String(session.threadId === activeThread && terminals.active === null),
    );
    element.tabIndex = 0;
    element.title = session.title || session.threadId;
    activity.attach(element, selectedWorkspace, selectedProject, session.threadId);
    if (session.status) activity.observe(session, selectedWorkspace, selectedProject);
    const label = text("span", session.title || session.threadId, "session-title");
    const close = text("button", "×", "close-tab");
    close.type = "button";
    close.setAttribute("aria-label", `Close ${session.title || "session"}`);
    element.append(label, close);
    element.addEventListener("click", () => run(() => openSession(session.threadId)));
    element.addEventListener("keydown", (event) => {
      if (event.target === element && (event.key === "Enter" || event.key === " ")) {
        event.preventDefault();
        run(() => openSession(session.threadId));
      }
    });
    close.addEventListener("click", (event) => {
      event.stopPropagation();
      run(() => closeSession(session.threadId));
    });
    return element;
  }

  function projectSessions(sessions = []) {
    const result = [...sessions];
    for (const session of openedSessions.values()) {
      if (session.workspaceId === selectedWorkspace && session.projectName === selectedProject
        && !result.some((item) => item.threadId === session.threadId)) result.push(session);
    }
    const key = projectSessionKey(selectedWorkspace, selectedProject);
    const remaining = new Map(result.map((session) => [session.threadId, session]));
    const ordered = [];
    for (const threadId of sessionTabOrders.get(key) || []) {
      if (remaining.has(threadId)) {
        ordered.push(remaining.get(threadId));
        remaining.delete(threadId);
      }
    }
    ordered.push(...remaining.values());
    sessionTabOrders.set(key, ordered.map((session) => session.threadId));
    return ordered;
  }

  function focusSessionPrompt(frame) {
    if (matchMedia("(pointer: coarse)").matches) return;
    frame.contentWindow?.postMessage({ type: "xedoc-focus-prompt" }, location.origin);
  }

  function visibleProjectButtons() {
    return [...byId("projects").children]
      .filter((row) => !row.hidden)
      .map((row) => row.querySelector(".project"))
      .filter(Boolean);
  }

  function setProjectSearchHighlight(target) {
    for (const project of byId("projects").querySelectorAll(".project")) {
      project.classList.toggle("search-active", project === target);
    }
    target?.scrollIntoView({ block: "nearest" });
  }

  function handleHostShortcut(event) {
    if (!event.metaKey || event.ctrlKey || event.altKey || event.shiftKey
      || event.isComposing || event.defaultPrevented) return;
    if (document.querySelector("dialog[open]")) return;
    if (event.key.toLowerCase() === "s") {
      event.preventDefault();
      const search = byId("project-search");
      if (search.hidden) byId("search-projects").click();
      search.focus();
      search.select();
      return;
    }
    if (!["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(event.key)) return;
    // Keep native line-start/end movement while a text field has content.
    const editable = event.target?.closest?.("input, textarea, [contenteditable]:not([contenteditable=\"false\"])");
    if (editable && (editable.value ?? editable.textContent).trim()) return;
    const vertical = event.key === "ArrowUp" || event.key === "ArrowDown";
    if (!vertical && byId("session-workspace").hidden) return;
    const items = vertical
      ? visibleProjectButtons()
      : [...byId("sessions").querySelectorAll('[role="tab"]')];
    if (!items.length) return;
    event.preventDefault();
    const current = items.findIndex((item) => vertical
      ? item.dataset.name === selectedProject
      : item.getAttribute("aria-selected") === "true");
    const step = event.key === "ArrowRight" || event.key === "ArrowDown" ? 1 : -1;
    const next = current < 0 ? (step > 0 ? 0 : items.length - 1) : (current + step + items.length) % items.length;
    if (next !== current) items[next].click();
  }
  document.addEventListener("keydown", handleHostShortcut, true);

  async function openSession(threadId, archived = false) {
    const workspaceId = selectedWorkspace;
    const projectName = selectedProject;
    if (!workspaceId || !projectName) return;
    terminals.hideAll();
    const request = ++sessionRequest;
    const cachedFrame = sessionFrames.get(threadId);
    if (cachedFrame && openedSessions.has(threadId)) {
      activeThread = threadId;
      saveView();
      byId("session-view").hidden = false;
      byId("session-loading").hidden = true;
      showOnlySessionFrame(cachedFrame);
      document.querySelectorAll("#sessions .session-tab").forEach((tab) => {
        tab.setAttribute("aria-selected", String(tab.dataset.threadId === threadId));
      });
      markActiveSessionVisited();
      activity.markVisible();
      focusSessionPrompt(cachedFrame);
      return;
    }
    byId("session-view").hidden = false;
    byId("session-loading").hidden = false;
    hideSessionFrames();
    try {
      const openedSession = await api("session/open", {
        workspaceId,
        projectName,
        threadId,
        archived,
      });
      if (request !== sessionRequest || workspaceId !== selectedWorkspace || projectName !== selectedProject) return;
      activeThread = threadId;
      saveView();
      openedSessions.set(threadId, { ...openedSession, workspaceId, projectName, threadId });
      const existingTab = [...byId("sessions").children].find(
        (tab) => tab.dataset.threadId === threadId,
      );
      if (existingTab) {
        updateSessionTitle(threadId, openedSession.title);
      } else {
        const tab = sessionTab({ ...openedSession, threadId });
        byId("sessions").append(tab);
        tab.scrollIntoView({ block: "nearest", inline: "end" });
      }
      byId("session-empty").hidden = true;
      document.querySelectorAll("#sessions .session-tab").forEach((tab) => {
        tab.setAttribute("aria-selected", String(tab.dataset.threadId === threadId));
      });
      const result = await api("session/gui", { workspaceId, projectName, threadId });
      if (request !== sessionRequest || workspaceId !== selectedWorkspace || projectName !== selectedProject) return;
      let frame = sessionFrames.get(threadId);
      if (!frame) {
        frame = document.createElement("iframe");
        frame.className = "session-frame";
        frame.allow = "microphone";
        frame.title = openedSession.title || "Xedoc session";
        frame.addEventListener("load", () => {
          frame.contentWindow.addEventListener("keydown", handleHostShortcut, true);
          if (activeThread !== threadId || terminals.active) return;
          byId("session-loading").hidden = true;
          focusSessionPrompt(frame);
        });
        sessionFrames.set(threadId, frame);
        byId("session-frames").append(frame);
      }
      if (frame.getAttribute("src") !== result.guiUrl) frame.src = result.guiUrl;
      else {
        byId("session-loading").hidden = true;
        focusSessionPrompt(frame);
      }
      showOnlySessionFrame(frame);
      markActiveSessionVisited();
      activity.markVisible();
    } catch (error) {
      if (request === sessionRequest) byId("session-loading").hidden = true;
      throw error;
    }
  }

  window.xedocOpenSession = async (route) => {
    const fields = ["username", "workspaceId", "projectName", "threadId"];
    if (!route || fields.some((key) =>
      typeof route[key] !== "string" || !route[key].trim() || route[key].length > 1024
    )) throw new Error("Invalid session notification.");
    const { username, workspaceId, projectName, threadId } = route;
    const generation = accountGeneration;
    const viewRequest = projectViewRequest;
    const isAccountCurrent = () => generation === accountGeneration
      && state?.account?.username === username
      && state.workspaces.some((workspace) => workspace.workspaceId === workspaceId);
    if (!isAccountCurrent()) throw new Error("Sign in to the notification's account first.");
    const projects = await api(query("projects", { workspaceId }));
    if (!isAccountCurrent() || viewRequest !== projectViewRequest) {
      throw new Error("Session navigation was interrupted.");
    }
    if (!projects.projects?.some((project) => project.name === projectName)) {
      throw new Error("The notification's project is no longer available.");
    }
    const history = await api(query("project/sessions", {
      workspaceId, projectName, includeHistory: "1",
    }));
    if (!isAccountCurrent() || viewRequest !== projectViewRequest) {
      throw new Error("Session navigation was interrupted.");
    }
    const session = history.sessions?.find((item) => item.threadId === threadId);
    if (!session) throw new Error("The notification's session is no longer available.");
    saveView();
    projectRequest++;
    projectViewRequest++;
    selectedWorkspace = workspaceId;
    selectedProject = projectName;
    activeThread = threadId;
    projectCache.set(projectCacheKey(workspaceId), projects.projects);
    storeProjectPins(workspaceId, state.account.username, projects.pins);
    const opening = openSession(threadId, session.archived === true);
    const request = sessionRequest;
    await opening;
    if (!isAccountCurrent() || request !== sessionRequest
      || selectedWorkspace !== workspaceId || selectedProject !== projectName
      || activeThread !== threadId || !sessionFrames.has(threadId)) {
      throw new Error("Session navigation was interrupted.");
    }
    await renderWorkspace();
    if (!isAccountCurrent() || selectedWorkspace !== workspaceId
      || selectedProject !== projectName || activeThread !== threadId
      || sessionFrames.get(threadId)?.hidden !== false) {
      throw new Error("Session navigation was interrupted.");
    }
    return true;
  };

  async function closeSession(threadId) {
    const workspaceId = selectedWorkspace;
    const projectName = selectedProject;
    const frame = sessionFrames.get(threadId);
    if (frame) {
      frame.dataset.closing = "true";
      await sessionRebindings.get(frame);
      threadId = [...sessionFrames].find(([, item]) => item === frame)?.[0] || threadId;
    }
    sessionRequest++;
    try {
      await api("session/close", { workspaceId, projectName, threadId });
    } catch (error) {
      if (frame) delete frame.dataset.closing;
      throw error;
    }
    const closingFrame = sessionFrames.get(threadId);
    if (closingFrame) hideSessionFrame(closingFrame);
    closingFrame?.remove();
    sessionFrames.delete(threadId);
    openedSessions.delete(threadId);
    const key = projectSessionKey(workspaceId, projectName);
    sessionTabOrders.set(key, (sessionTabOrders.get(key) || []).filter((id) => id !== threadId));
    pluginPanels.removeSession(threadId);
    activity.releaseLive(threadId);
    sessionCache.delete(projectSessionKey(workspaceId, projectName));
    if (threadId === activeThread) {
      activeThread = null;
      byId("session-view").hidden = true;
    }
    await renderWorkspace();
  }

  byId("instant-chat").addEventListener("click", () => run(async () => {
    const control = byId("instant-chat");
    control.disabled = true;
    const generation = accountGeneration;
    try {
      const result = await api("session/instant", {});
      if (!state || generation !== accountGeneration) return;
      saveView();
      sessionRequest++;
      terminals.hideAll();
      selectedWorkspace = result.workspaceId;
      selectedProject = result.projectName;
      activeThread = result.threadId;
      const key = projectSessionKey(selectedWorkspace, selectedProject);
      sessionCache.set(key, [result, ...(sessionCache.get(key) || [])]);
      projectCache.delete(projectCacheKey(selectedWorkspace));
      await renderWorkspace();
    } finally {
      control.disabled = false;
    }
  }));

  async function startNewSession() {
    byId("session-menu").hidePopover();
    terminals.hideAll();
    byId("session-view").hidden = false;
    byId("session-loading").hidden = false;
    hideSessionFrames();
    try {
      const result = await api("session/new", {
        workspaceId: selectedWorkspace,
        projectName: selectedProject,
      });
      const key = projectSessionKey(selectedWorkspace, selectedProject);
      const sessions = sessionCache.get(key) || [];
      if (!sessions.some((session) => session.threadId === result.threadId)) {
        sessions.unshift({ ...result, updatedAt: Math.floor(Date.now() / 1000) });
      }
      sessionCache.set(key, sessions);
      activeThread = result.threadId;
      await openSession(result.threadId);
    } catch (error) {
      byId("session-loading").hidden = true;
      throw error;
    }
  }

  function applyResumeFilter() {
    const query = byId("resume-search").value.trim().toLowerCase();
    const rows = [...byId("resume-sessions").querySelectorAll("button")];
    for (const row of rows) row.hidden = !row.dataset.search.includes(query);
    byId("resume-search-empty").hidden = !query || !rows.length || rows.some((row) => !row.hidden);
  }

  async function showResumePicker() {
    byId("session-menu").hidePopover();
    byId("resume-project").textContent = selectedProject;
    byId("resume-search").value = "";
    byId("resume-search-empty").hidden = true;
    byId("resume-sessions").replaceChildren(text("p", "Loading sessions…", "loading"));
    byId("resume-dialog").showModal();
    byId("resume-search").focus();
    let response;
    try {
      response = await api(query("project/sessions", {
        workspaceId: selectedWorkspace,
        projectName: selectedProject,
        includeHistory: "1",
      }));
    } catch (error) {
      byId("resume-sessions").replaceChildren(text("p", "Could not load sessions.", "muted"));
      throw error;
    }
    const sessions = response.sessions || [];
    byId("resume-sessions").replaceChildren(...sessions.map((session) => {
      const element = document.createElement("button");
      element.type = "button";
      element.dataset.search = `${session.title || ""} ${session.threadId}`.toLowerCase();
      element.append(text("span", session.title || session.threadId, "resume-session-title"), text("small",
        session.updatedAt ? new Date(session.updatedAt * 1000).toLocaleString() : ""));
      activity.observe(session, selectedWorkspace, selectedProject);
      const state = activity.attach(element, selectedWorkspace, selectedProject, session.threadId);
      const running = text("span", "RUNNING", "resume-session-running");
      running.dataset.kind = "active";
      state.append(running);
      element.addEventListener("click", () => run(async () => {
        byId("resume-dialog").close();
        activeThread = session.threadId;
        await openSession(session.threadId, session.archived);
      }));
      return element;
    }));
    activity.paint();
    applyResumeFilter();
    if (!sessions.length) byId("resume-sessions").append(text("p", "No previous sessions in this project.", "muted"));
  }

  function form(id, action) {
    byId(id).addEventListener("submit", (event) => {
      event.preventDefault();
      const element = event.currentTarget;
      run(async () => {
        const submit = element.querySelector("button:not([type=button])");
        if (submit) submit.disabled = true;
        try {
          await action(new FormData(element), element);
        } finally {
          if (submit) submit.disabled = false;
        }
      });
    });
  }

  document.querySelectorAll("[data-close]").forEach((element) => {
    element.addEventListener("click", () => element.closest("dialog").close());
  });
  byId("add-workspace").addEventListener("click", () => {
    byId("workspace-form").reset();
    byId("workspace-dialog").showModal();
  });
  form("workspace-form", async (data) => {
    await api("workspace/add", {
      workspaceId: data.get("workspaceId"),
      root: data.get("root"),
      create: data.has("create"),
    });
    byId("workspace-dialog").close();
    projectCache.clear();
    projectActivityLoaded.clear();
    projectActivityRefreshAt.clear();
    await refresh();
  });
  byId("search-projects").addEventListener("click", () => {
    const search = byId("project-search");
    const opening = search.hidden;
    search.hidden = !opening;
    byId("search-projects").setAttribute("aria-expanded", String(opening));
    if (opening) {
      search.focus();
    } else {
      search.value = "";
      applyProjectFilter();
      setProjectSearchHighlight(null);
      byId("search-projects").focus();
    }
  });
  byId("project-search").addEventListener("input", () => {
    applyProjectFilter();
    const query = byId("project-search").value.trim();
    setProjectSearchHighlight(query ? visibleProjectButtons()[0] : null);
  });
  byId("project-search").addEventListener("keydown", (event) => {
    if (event.metaKey || event.ctrlKey || event.altKey || event.isComposing) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      const projects = visibleProjectButtons();
      if (!projects.length) return;
      event.preventDefault();
      const current = projects.findIndex((project) => project.classList.contains("search-active"));
      const step = event.key === "ArrowDown" ? 1 : -1;
      const next = current < 0 ? (step > 0 ? 0 : projects.length - 1) : (current + step + projects.length) % projects.length;
      setProjectSearchHighlight(projects[next]);
      return;
    }
    if (event.key === "Enter") {
      const target = byId("projects").querySelector(".project.search-active")
        || visibleProjectButtons()[0];
      if (!target) return;
      event.preventDefault();
      byId("search-projects").click();
      target.click();
      return;
    }
    if (event.key !== "Escape") return;
    event.preventDefault();
    byId("search-projects").click();
  });
  function setProjectSource(source) {
    projectSource = source;
    const cloning = source === "clone";
    const github = source === "github";
    const usingClone = cloning || github;
    document.querySelectorAll("[data-project-source]").forEach((button) => {
      button.setAttribute("aria-pressed", String(button.dataset.projectSource === source));
    });
    byId("project-name-field").hidden = usingClone;
    const name = byId("project-form").elements.namedItem("name");
    name.disabled = usingClone;
    name.required = !usingClone;
    byId("project-clone-fields").hidden = !usingClone;
    const url = byId("project-form").elements.namedItem("url");
    url.disabled = !usingClone;
    url.required = usingClone;
    url.type = github ? "text" : "url";
    url.placeholder = github ? "owner/repository or https://github.com/owner/repository" : "https://github.com/owner/repository.git";
    byId("project-clone-label").textContent = github ? "GitHub repository or URL" : "Public HTTPS repository URL";
    byId("project-clone-help").hidden = !github;
    byId("project-form").elements.namedItem("cloneName").disabled = !usingClone;
    byId("project-submit").textContent = usingClone ? "Clone" : "Create";
  }
  document.querySelectorAll("[data-project-source]").forEach((button) => {
    button.addEventListener("click", () => setProjectSource(button.dataset.projectSource));
  });
  byId("new-project").addEventListener("click", () => run(async () => {
    if (!selectedWorkspace) return;
    if (state.workspaces.find((entry) => entry.workspaceId === selectedWorkspace)?.external) {
      await browse();
      chooseDirectory = async (path) => {
        byId("choose-directory").disabled = true;
        try {
          const result = await api("project/open-folder", { path });
          const workspaceId = result.workspaceId;
          selectedWorkspace = workspaceId;
          selectedProject = result.projectName;
          activeThread = result.threadId;
          sessionCache.set(projectSessionKey(workspaceId, selectedProject), [result]);
          projectCache.delete(projectCacheKey(workspaceId));
          byId("picker").close();
          await renderWorkspace();
        } finally {
          byId("choose-directory").disabled = false;
        }
      };
      byId("picker").showModal();
      return;
    }
    byId("project-form").reset();
    setProjectSource("create");
    byId("project-dialog").showModal();
  }));
  form("project-form", async (data) => {
    let name = data.get("name");
    if (projectSource === "clone" || projectSource === "github") {
      const submit = byId("project-submit");
      submit.textContent = "Cloning…";
      try {
        const result = await api("project/clone", {
          workspaceId: selectedWorkspace,
          url: data.get("url"),
          name: data.get("cloneName"),
          source: projectSource === "github" ? "github" : "https",
        });
        name = result.name;
      } finally {
        submit.textContent = "Clone";
      }
    } else {
      await api("project/create", { workspaceId: selectedWorkspace, name });
    }
    byId("project-dialog").close();
    selectedProject = name;
    byId("project-search").value = "";
    applyProjectFilter();
    const cacheKey = projectCacheKey(selectedWorkspace);
    projectCache.delete(cacheKey);
    projectActivityLoaded.delete(cacheKey);
    projectActivityRefreshAt.delete(cacheKey);
    await renderWorkspace();
  });
  async function browse(path = "") {
    const result = await api(`browse${path ? `?path=${encodeURIComponent(path)}` : ""}`);
    byId("picker-path").value = result.path;
    byId("directories").replaceChildren(
      ...(result.parent ? [button("↑ Parent directory", () => browse(result.parent))] : []),
      ...result.entries.map((entry) => button(`▸ ${entry.name}`, () => browse(entry.path))),
    );
  }
  byId("browse").addEventListener("click", () => run(async () => {
    await browse(byId("workspace-form").elements.root.value);
    chooseDirectory = (path) => {
      byId("workspace-form").elements.root.value = path;
      byId("picker").close();
    };
    byId("picker").showModal();
  }));
  form("picker-form", async () => browse(byId("picker-path").value));
  byId("choose-directory").addEventListener("click", () => run(async () => {
    await chooseDirectory?.(byId("picker-path").value);
  }));
  byId("picker").addEventListener("close", () => {
    chooseDirectory = null;
  });
  let openMenuWithKeyboard = false;
  byId("session-menu").addEventListener("beforetoggle", (event) => {
    if (event.newState !== "open") return;
    if (!selectedProject) event.preventDefault();
    event.currentTarget.style.visibility = "hidden";
  });
  byId("session-menu").addEventListener("toggle", (event) => {
    const menu = event.currentTarget;
    const open = event.newState === "open";
    byId("session-menu-button").setAttribute("aria-expanded", String(open));
    if (!open) {
      menu.style.visibility = "hidden";
      return;
    }
    const anchor = byId("session-menu-button").getBoundingClientRect();
    const bounds = menu.getBoundingClientRect();
    menu.style.left = `${Math.max(8, Math.min(anchor.left, innerWidth - bounds.width - 8))}px`;
    menu.style.top = `${Math.max(8, Math.min(anchor.bottom + 4, innerHeight - bounds.height - 8))}px`;
    menu.style.visibility = "visible";
    byId("new-session").focus({ focusVisible: openMenuWithKeyboard });
    openMenuWithKeyboard = false;
  });
  window.xedocOpenSessionMenu = () => {
    const menu = byId("session-menu");
    if (menu.matches(":popover-open")) {
      byId("new-session").focus({ focusVisible: true });
      return;
    }
    openMenuWithKeyboard = true;
    menu.showPopover();
    if (!menu.matches(":popover-open")) openMenuWithKeyboard = false;
  };
  byId("session-menu").addEventListener("pointermove", (event) => {
    if (event.pointerType === "touch") return;
    event.target.closest("button")?.focus();
  });
  byId("session-menu").addEventListener("keydown", (event) => {
    if (event.key === "Tab") {
      event.currentTarget.hidePopover();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const items = [...event.currentTarget.querySelectorAll("button")].filter((item) => !item.hidden && !item.disabled);
    const index = items.indexOf(document.activeElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1
      : (index + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
    items[next].focus();
  });
  window.addEventListener("resize", () => byId("session-menu").hidePopover());
  window.addEventListener("blur", () => byId("session-menu").hidePopover());
  byId("new-session").addEventListener("click", () => run(startNewSession));
  byId("new-terminal").addEventListener("click", () => run(() => {
    byId("session-menu").hidePopover();
    return terminals.create(selectedWorkspace, selectedProject);
  }));
  byId("resume-session").addEventListener("click", () => run(showResumePicker));
  byId("resume-search").addEventListener("input", applyResumeFilter);
  byId("resume-dialog").addEventListener("keydown", (event) => {
    if (event.isComposing || event.ctrlKey || event.metaKey || event.altKey) return;
    const rows = [...byId("resume-sessions").querySelectorAll("button")].filter((row) => !row.hidden);
    if (event.key === "Enter" && event.target === byId("resume-search")) {
      event.preventDefault();
      rows[0]?.click();
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (!rows.length) return;
      const index = rows.indexOf(document.activeElement);
      const next = event.key === "ArrowDown" ? (index + 1) % rows.length
        : (index < 0 ? rows.length - 1 : (index - 1 + rows.length) % rows.length);
      rows[next]?.focus();
    }
  });
  byId("host-name-button").addEventListener("click", () => showDiscoveredHosts());
  byId("hosts-dialog").addEventListener("close", () => {
    hostDiscoveryGeneration++;
    byId("host-name-button").setAttribute("aria-expanded", "false");
  });

  byId("settings-button").addEventListener("click", () => {
    const request = ++settingsRequest;
    discoverySetting = null;
    bridgeSetting = null;
    byId("sans-font").value = window.xedocSansFont();
    byId("mono-font").value = window.xedocMonoFont();
    byId("computer-settings").hidden = !state?.canConfigureDiscovery && !state?.canConfigureBridge;
    byId("discovery-settings").hidden = !state?.canConfigureDiscovery;
    byId("discovery-enabled").checked = false;
    byId("discovery-enabled").disabled = true;
    byId("discovery-status").textContent = "Loading discovery setting…";
    byId("bridge-settings").hidden = !state?.canConfigureBridge;
    byId("bridge-enabled").checked = false;
    byId("bridge-enabled").disabled = true;
    byId("bridge-status").textContent = "Loading bridge setting…";
    byId("settings-dialog").showModal();
    if (state?.canConfigureDiscovery) run(async () => {
      try {
        const result = await api("settings/discovery");
        if (request !== settingsRequest) return;
        if (typeof result.enabled !== "boolean") throw new Error("Unexpected discovery setting from the host.");
        discoverySetting = result.enabled;
        byId("discovery-enabled").checked = result.enabled;
        byId("discovery-enabled").disabled = false;
        byId("discovery-status").textContent = "";
      } catch (error) {
        if (request === settingsRequest) byId("discovery-status").textContent = error.message;
      }
    });
    if (state?.canConfigureBridge) run(async () => {
      try {
        const result = await api("settings/bridge");
        if (request !== settingsRequest) return;
        if (typeof result.enabled !== "boolean" || typeof result.configured !== "boolean") {
          throw new Error("Unexpected bridge setting from the host.");
        }
        bridgeSetting = result.enabled;
        byId("bridge-enabled").checked = result.enabled;
        byId("bridge-enabled").disabled = false;
        byId("bridge-status").textContent = result.configured ? "" : "Bridge setup required on this computer before it can connect.";
      } catch (error) {
        if (request === settingsRequest) byId("bridge-status").textContent = error.message;
      }
    });
  });
  byId("settings-dialog").addEventListener("close", () => { settingsRequest++; });
  form("settings-form", async (data) => {
    const request = settingsRequest;
    const discoveryEnabled = discoverySetting !== null && !byId("discovery-enabled").disabled
      ? data.has("discoveryEnabled") : null;
    const bridgeEnabled = bridgeSetting !== null && !byId("bridge-enabled").disabled
      ? data.has("bridgeEnabled") : null;
    if (discoveryEnabled !== null && discoveryEnabled !== discoverySetting) {
      try {
        const result = await api("settings/discovery", { enabled: discoveryEnabled });
        if (request !== settingsRequest) return;
        if (result.enabled !== discoveryEnabled || result.applied !== true) {
          throw new Error("The discovery setting could not be applied. Try again.");
        }
        discoverySetting = discoveryEnabled;
      } catch (error) {
        if (request !== settingsRequest) return;
        byId("discovery-status").textContent = error.message;
        throw error;
      }
    }
    if (bridgeEnabled !== null && bridgeEnabled !== bridgeSetting) {
      byId("bridge-enabled").disabled = true;
      byId("bridge-status").textContent = "Applying bridge setting…";
      try {
        const result = await api("settings/bridge", { enabled: bridgeEnabled });
        if (request !== settingsRequest) return;
        if (result.enabled !== bridgeEnabled || typeof result.configured !== "boolean" || result.applied !== true) {
          throw new Error("The bridge setting could not be applied. Try again.");
        }
        bridgeSetting = result.enabled;
        byId("bridge-status").textContent = result.configured ? "" : "Bridge setup required on this computer before it can connect.";
      } catch (error) {
        if (request !== settingsRequest) return;
        byId("bridge-status").textContent = error.message;
        throw error;
      } finally {
        if (request === settingsRequest) byId("bridge-enabled").disabled = false;
      }
    }
    // Same-origin session frames pick this up through their storage event.
    localStorage.setItem("xedoc-mono-font", data.get("monoFont").trim());
    localStorage.setItem("xedoc-sans-font", data.get("sansFont"));
    window.xedocApplySansFont();
    await terminals.setFont();
    if (request === settingsRequest) byId("settings-dialog").close();
  });
  setInterval(() => {
    if (state && !byId("host-view").hidden) {
      refreshRestartState();
    }
  }, 10000);
  run(async () => {
    try {
      await refresh();
    } catch (error) {
      if (error.status !== 401 && error.status !== 403) throw error;
      showPairingRequired();
    }
  });
})();
