"use strict";

// Requests go through the main process (local access or the host page).
const api = window.xedoc;
const $ = (id) => document.getElementById(id);
$("share").hidden = api.platform !== "darwin";
if (api.platform === "darwin") {
  $("local-help").textContent = "For this Mac’s host, connect using This Mac in Hosts. For another host, connect using its saved pairing and retry.";
}
const model = {
  origin: "", enabled: null, canInvite: false, route: null, supportsRoutes: false,
  bridgeStatus: "", suggestedPort: null, invitation: "",
  invitationID: "", preview: null, expiresAt: 0, status: "pending", failure: null, working: false,
  scopeChoices: null, scopeMode: "all", scope: { workspaces: [], projects: Object.create(null) }, invitationScope: "",
};
$("setup").before(Object.assign(document.createElement("p"), {
  id: "bridge-disabled", className: "secondary", hidden: true,
  textContent: "Bridge access is disabled on this host. Enable Bridge access in Settings on that computer, or choose Local network · Direct.",
}));

function selectedScope() {
  if (model.scopeMode === "all") return null;
  if (!model.scopeChoices || (!model.scope.workspaces.length && !Object.keys(model.scope.projects).length)) {
    throw new Error("Select at least one workspace or project before creating an invitation.");
  }
  return structuredClone(model.scope);
}

function scopeSummary(scope) {
  if (scope === null) return "All workspaces and projects";
  return model.scopeChoices.flatMap((workspace) => {
    const label = workspace.label || workspace.workspaceId;
    return scope.workspaces.includes(workspace.workspaceId) ? [`${label} · All projects`]
      : workspace.projects.filter((project) => scope.projects[workspace.workspaceId]?.includes(project.name))
        .map((project) => `${label} / ${project.label || project.name}`);
  }).join("\n");
}

function loadScopeChoices(choices) {
  model.scopeChoices = null;
  $("scope-items").replaceChildren();
  if (!Array.isArray(choices) || choices.length > 128) return;
  let projectCount = 0;
  const ids = new Set();
  for (const workspace of choices) {
    if (!workspace || typeof workspace.workspaceId !== "string" || !workspace.workspaceId
      || ids.has(workspace.workspaceId) || !Array.isArray(workspace.projects)) return;
    ids.add(workspace.workspaceId);
    projectCount += workspace.projects.length;
    if (projectCount > 512) return;
    const names = new Set();
    for (const project of workspace.projects) {
      if (!project || typeof project.name !== "string" || !project.name || names.has(project.name)) return;
      names.add(project.name);
    }
  }
  model.scopeChoices = choices;
  model.scope.workspaces = model.scope.workspaces.filter((id) => ids.has(id));
  for (const id of Object.keys(model.scope.projects)) {
    const workspace = choices.find((entry) => entry.workspaceId === id);
    const names = model.scope.projects[id].filter((name) => workspace?.projects.some((entry) => entry.name === name));
    if (names.length) model.scope.projects[id] = names;
    else delete model.scope.projects[id];
  }
  for (const workspace of choices) {
    const group = document.createElement("div");
    const label = document.createElement("label");
    const checkbox = document.createElement("input");
    checkbox.type = "checkbox";
    checkbox.dataset.workspace = workspace.workspaceId;
    label.append(checkbox, document.createTextNode(`${workspace.label || workspace.workspaceId} · All projects`));
    group.append(label);
    const projects = document.createElement("div");
    projects.className = "pairing-scope-projects";
    for (const project of workspace.projects) {
      const projectLabel = document.createElement("label");
      const projectCheckbox = document.createElement("input");
      projectCheckbox.type = "checkbox";
      projectCheckbox.dataset.workspace = workspace.workspaceId;
      projectCheckbox.dataset.project = project.name;
      projectLabel.append(projectCheckbox, document.createTextNode(project.label || project.name));
      projects.append(projectLabel);
    }
    group.append(projects);
    $("scope-items").append(group);
  }
}

async function request(path, body = null) {
  const response = await api.invoke("request", path, body);
  if (response.error) throw new Error(response.error);
  return response.result;
}

function suggestedPort(text) {
  try {
    const url = new URL(text);
    const port = Number(url.port);
    return url.protocol === "https:" && url.hostname === "sendnix.de" && port >= 50001 && port <= 50010
      && `https://sendnix.de:${port}` === text ? port : null;
  } catch {
    return null;
  }
}

async function update(create) {
  model.working = true;
  model.failure = null;
  render();
  try {
    const body = model.supportsRoutes ? { route: model.route } : {};
    const scope = create ? selectedScope() : null;
    if (create && model.scopeChoices !== null) body.scope = scope;
    const result = await request(create ? "device/invite" : "device/pairing", create ? body : null);
    if (create) {
      const { invitation, invitationId, expiresAt } = result;
      if (typeof invitation !== "string" || typeof invitationId !== "string" || typeof expiresAt !== "number") {
        throw new Error("Unexpected invitation from the host.");
      }
      const preview = await api.invoke("preview", invitation);
      if (preview.error) throw new Error(preview.error);
      Object.assign(model, {
        invitation, preview, expiresAt, status: "pending", invitationID: invitationId, enabled: true,
        invitationScope: scopeSummary(scope),
      });
      poll(invitationId);
    } else {
      if (typeof result.enabled !== "boolean") {
        throw new Error("Update the host to a version that supports device pairing.");
      }
      loadScopeChoices(result.scopeChoices);
      model.supportsRoutes = Array.isArray(result.routes);
      const routes = model.supportsRoutes ? result.routes : result.enabled
        ? [{ route: result.networkMode === "external" ? "direct" : "bridge", origin: result.origin }] : [];
      model.route ??= routes.some((entry) => entry.route === "direct") ? "direct"
        : routes.some((entry) => entry.route === "bridge") ? "bridge" : "direct";
      const selected = routes.find((entry) => entry.route === model.route);
      model.origin = selected?.origin ?? "";
      model.enabled = result.enabled;
      model.canInvite = (typeof result.canInvite === "boolean" ? result.canInvite : result.enabled)
        && Boolean(selected);
      model.bridgeStatus = "";
      model.suggestedPort = null;
      if (model.route === "bridge") {
        const setup = await request("device/bridge-setup");
        if (!["ready", "mismatch", "unreachable", "unconfigured", "disabled"].includes(setup.status)) {
          throw new Error("Update the host to check bridge port availability.");
        }
        model.bridgeStatus = setup.status;
        model.suggestedPort = setup.status !== "disabled" && typeof setup.suggestedOrigin === "string"
          ? suggestedPort(setup.suggestedOrigin) : null;
        model.canInvite &&= setup.status === "ready";
      }
    }
  } catch (error) {
    model.canInvite = false;
    if (create) Object.assign(model, { canInvite: false, invitation: "", invitationID: "", preview: null });
    model.failure = error.message;
  }
  model.working = false;
  render();
}

async function poll(invitationID) {
  while (model.invitationID === invitationID && model.status === "pending") {
    await new Promise((resolve) => setTimeout(resolve, 2_000));
    if (model.invitationID !== invitationID) return;
    try {
      const result = await request("device/pairing-status", { invitationId: invitationID });
      if (model.invitationID !== invitationID) return;
      if (!["pending", "completed", "expired", "replaced"].includes(result.status)) {
        throw new Error("Unexpected pairing status from the host.");
      }
      model.status = result.status;
      model.failure = null;
    } catch (error) {
      if (model.invitationID !== invitationID) return;
      model.failure = error.message;
      if (Date.now() >= model.expiresAt * 1000) model.status = "expired";
    }
    render();
  }
}

function render() {
  const { status, preview, working } = model;
  const completed = status === "completed";
  $("step").textContent = !model.invitation ? `Step 1 of 3 · On this ${api.platform === "darwin" ? "Mac" : "computer"}`
    : completed ? "Step 3 of 3 · On the other device" : "Step 2 of 3 · On the other device";
  $("origin").textContent = preview?.origin ?? model.origin;
  $("route-choice").hidden = completed || Boolean(preview) || !model.supportsRoutes;
  $("route").value = model.route ?? "direct";
  $("route").disabled = working;
  $("scope-mode").value = model.scopeMode;
  $("scope-mode").disabled = working;
  $("scope-mode").querySelector('[value="selected"]').disabled = model.scopeChoices === null;
  $("scope-items").hidden = model.scopeMode !== "selected";
  const scopeEmpty = model.scopeMode === "selected"
    && (!model.scopeChoices || (!model.scope.workspaces.length && !Object.keys(model.scope.projects).length));
  $("scope-empty").hidden = !scopeEmpty;
  $("scope-help").textContent = model.scopeChoices === null
    ? "Update this host to select a restricted pairing scope."
    : model.scopeMode === "all" ? "Includes current and future workspaces and projects."
      : "A workspace allows all its current and future projects. Individual projects allow only those projects.";
  for (const checkbox of $("scope-items").querySelectorAll("input")) {
    const wholeWorkspace = model.scope.workspaces.includes(checkbox.dataset.workspace);
    checkbox.checked = wholeWorkspace || Boolean(model.scope.projects[checkbox.dataset.workspace]?.includes(checkbox.dataset.project));
    checkbox.disabled = working || (Boolean(checkbox.dataset.project) && wholeWorkspace);
  }
  $("invitation-scope").textContent = model.invitationScope;
  $("route-help").textContent = model.route === "bridge"
    ? "Create a single-use invitation to reach this host across networks through its sendnix bridge."
    : "Create a single-use invitation to reach this host directly on your local network. No bridge is needed.";
  $("completed").hidden = !completed;
  $("invitation").hidden = completed || !preview;
  $("ready").hidden = completed || Boolean(preview) || !model.canInvite;
  const needsSetup = !completed && !preview && !model.canInvite && model.enabled !== null;
  const bridgeDisabled = model.bridgeStatus === "disabled";
  $("bridge-disabled").hidden = !needsSetup || model.route !== "bridge" || !bridgeDisabled;
  $("setup").hidden = !needsSetup || model.route !== "bridge" || bridgeDisabled;
  $("lan-setup").hidden = !needsSetup || model.route !== "direct";
  $("checking").hidden = completed || Boolean(preview) || model.canInvite || model.enabled !== null
    || Boolean(model.failure);
  if (preview) {
    $("fingerprint").textContent = preview.fingerprint;
    $("copy").disabled = status !== "pending";
    $("share").disabled = status !== "pending";
    $("pending").hidden = status !== "pending";
    const time = new Date(model.expiresAt * 1000).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
    $("expires").textContent = `Single use · Expires ${time}. Creating another invitation replaces this one.`;
    $("ended").hidden = status === "pending";
    $("ended").textContent = status === "expired"
      ? "This invitation expired. Create another invitation, then paste and verify it again on the other device."
      : "Another invitation replaced this one. Use the newest invitation, or create another here.";
  }
  $("mismatch").hidden = model.bridgeStatus !== "mismatch";
  $("unreachable").hidden = model.bridgeStatus !== "unreachable";
  $("checking-ports").hidden = !working;
  $("suggested").hidden = working || !model.suggestedPort;
  $("no-port").hidden = working || Boolean(model.suggestedPort);
  if (model.suggestedPort) {
    $("suggested-port").textContent = `Port ${model.suggestedPort} appears unused on sendnix.de.`;
    $("suggested-intro").textContent = model.bridgeStatus === "unreachable"
      ? "Only if you intend to change this host’s port:" : "Run on the host you want to reach:";
    $("suggested-command").textContent =
      `xedoc-remote-agentd device-pairing setup --bridge-origin https://sendnix.de:${model.suggestedPort}`;
  }
  $("failure").hidden = !model.failure;
  $("failure").firstElementChild.textContent = model.failure ?? "";
  $("close").textContent = completed ? "Done" : "Close";
  $("close").disabled = working;
  $("working").hidden = !working;
  $("action").hidden = completed;
  $("action").disabled = working || (!preview && model.canInvite && scopeEmpty);
  $("action").textContent = model.canInvite ? (model.invitation ? "New invitation" : "Create invitation") : "Check again";
}

$("copy").addEventListener("click", () => api.invoke("copy", model.invitation));
$("share").addEventListener("click", () => api.invoke("share", model.invitation));
$("close").addEventListener("click", () => api.invoke("close"));
$("action").addEventListener("click", () => {
  if (model.preview) {
    Object.assign(model, { invitation: "", invitationID: "", preview: null, status: "pending", failure: null });
    update(false);
  } else update(model.canInvite);
});
$("scope-mode").addEventListener("change", () => {
  model.scopeMode = $("scope-mode").value;
  render();
});
$("scope-items").addEventListener("change", (event) => {
  const { workspace, project } = event.target.dataset;
  if (!workspace) return;
  if (project) {
    const names = new Set(model.scope.projects[workspace] ?? []);
    if (event.target.checked) names.add(project);
    else names.delete(project);
    if (names.size) model.scope.projects[workspace] = [...names];
    else delete model.scope.projects[workspace];
  } else {
    model.scope.workspaces = model.scope.workspaces.filter((id) => id !== workspace);
    if (event.target.checked) {
      model.scope.workspaces.push(workspace);
      delete model.scope.projects[workspace];
    }
  }
  render();
});
$("route").addEventListener("change", () => {
  model.route = $("route").value;
  model.canInvite = false;
  update(false);
});
window.addEventListener("beforeunload", (event) => {
  if (model.working) event.returnValue = false;
});

api.invoke("origin").then((origin) => {
  model.origin = origin;
  render();
  update(false);
});
