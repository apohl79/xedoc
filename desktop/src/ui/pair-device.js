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
};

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
      });
      poll(invitationId);
    } else {
      if (typeof result.enabled !== "boolean") {
        throw new Error("Update the host to a version that supports device pairing.");
      }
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
        if (!["ready", "mismatch", "unreachable", "unconfigured"].includes(setup.status)) {
          throw new Error("Update the host to check bridge port availability.");
        }
        model.bridgeStatus = setup.status;
        model.suggestedPort = typeof setup.suggestedOrigin === "string" ? suggestedPort(setup.suggestedOrigin) : null;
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
  $("route-help").textContent = model.route === "bridge"
    ? "Create a single-use invitation to reach this host across networks through its sendnix bridge."
    : "Create a single-use invitation to reach this host directly on your local network. No bridge is needed.";
  $("completed").hidden = !completed;
  $("invitation").hidden = completed || !preview;
  $("ready").hidden = completed || Boolean(preview) || !model.canInvite;
  const needsSetup = !completed && !preview && !model.canInvite && model.enabled !== null;
  $("setup").hidden = !needsSetup || model.route !== "bridge";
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
  $("action").disabled = working;
  $("action").textContent = model.canInvite ? (model.invitation ? "New invitation" : "Create invitation") : "Check again";
}

$("copy").addEventListener("click", () => api.invoke("copy", model.invitation));
$("share").addEventListener("click", () => api.invoke("share", model.invitation));
$("close").addEventListener("click", () => api.invoke("close"));
$("action").addEventListener("click", () => update(model.canInvite));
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
