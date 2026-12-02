(() => {
  let docked = false;
  let hostView;
  let lock;
  let sidebar;
  function open(show) {
    if (!hostView) return;
    hostView.classList.toggle("sidebar-open", show);
    document.getElementById("sidebar-toggle").setAttribute("aria-expanded", String(show));
  }
  function layout() {
    if (!lock) return;
    if ((lock.getAttribute("aria-pressed") === "true") !== docked) lock.click();
    open(docked);
  }
  window.xedocMobileSidebar = (action, landscape) => {
    if (action === "layout") {
      docked = landscape;
      layout();
    } else {
      open(docked || action === "show");
    }
  };
  window.addEventListener("load", () => {
    let viewport = document.querySelector('meta[name="viewport"]');
    if (!viewport) {
      viewport = document.createElement("meta");
      viewport.name = "viewport";
      document.head.append(viewport);
    }
    viewport.content = "width=device-width, initial-scale=1, minimum-scale=1, maximum-scale=1, user-scalable=no";
    // Session CSP blocks inline style elements, but permits constructed stylesheets.
    const scrollingStyle = new CSSStyleSheet();
    scrollingStyle.replaceSync(`
      :root { font-size: 16px; }
      .session-heading h2,
      .history-image figcaption, .image-viewer figcaption,
      .question-meta, #question h2, .question-description, .question-notes-label,
      .question-actions button, .attachment figcaption, .attachment-filename,
      #menu button, .menu-empty, #plugin-composer-menu, #link-target-preview,
      #link-target-preview.link-actions,
      #activity, #activity .task-heading, #activity .task-row,
      #activity .agent-heading, #activity .agent-row, #activity .task-overflow,
      #live { font-size: 16px; }
      .entry-footer, .status-row, #quote-selection { font-size: 11px; }
      * { touch-action: pan-y !important; overscroll-behavior-x: none !important; }
      html, body, #session, #activity, #live, .session-tabs,
      .history-cell pre, .table-scroll { overflow-x: hidden !important; }
      #earlier { display: none !important; }
      .entry-footer { min-height: 44px; }
      #quote-selection {
        position: static !important; inset: auto !important;
        flex-shrink: 0; min-height: 44px; font-size: 11px; box-shadow: none;
      }
      .ios-phone #input { min-height: 44px; }
      .ios-phone #attach, .ios-phone #voice, .ios-phone #send {
        width: 44px; height: 44px; min-height: 44px; font-size: 22px;
      }
      .ios-phone #settings { gap: 2px; }
      .ios-phone #settings button {
        box-sizing: border-box; width: 38px; min-width: 38px; max-width: 38px;
        height: 44px; min-height: 44px; padding: 4px; justify-content: center;
        font-size: 0;
      }
      .ios-phone #router .router-mode, .ios-phone #routerTable .router-table {
        display: none;
      }
      .ios-phone #settings .router-icon { width: 18px; height: 18px; }
      .ios-phone #model::before, .ios-phone #effort::before {
        font-size: 19px; line-height: 1;
      }
      .ios-phone #model::before { content: "◉"; }
      .ios-phone #effort::before { content: "↗"; }
    `);
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, scrollingStyle];
    if (document.documentElement.classList.contains("ios-phone")) {
      document.getElementById("model")?.setAttribute("aria-label", "Change model");
      document.getElementById("model")?.setAttribute("title", "Change model");
      document.getElementById("effort")?.setAttribute("aria-label", "Change reasoning effort");
      document.getElementById("effort")?.setAttribute("title", "Change reasoning effort");
      document.getElementById("router")?.setAttribute("aria-label", "Change router mode");
    }
    const quote = document.getElementById("quote-selection");
    const attach = document.querySelector(".entry-footer #attach");
    if (quote && attach) attach.after(quote);
    for (const type of ["gesturestart", "gesturechange"]) {
      document.addEventListener(type, (event) => event.preventDefault(), { passive: false });
    }
    const history = document.getElementById("history");
    const earlier = document.getElementById("earlier");
    if (history && earlier) {
      const loadEarlier = () => {
        if (history.scrollTop <= 1 && !earlier.hidden && !earlier.disabled) earlier.click();
      };
      history.addEventListener("scroll", loadEarlier, { passive: true });
      new MutationObserver(loadEarlier).observe(earlier, {
        attributes: true, attributeFilter: ["hidden", "disabled"],
      });
    }
    if (window !== window.top) {
      document.addEventListener("pointerdown", () => {
        window.top.xedocMobileSidebar?.("hide");
      }, true);
    }
    document.querySelectorAll('input, select, textarea, [contenteditable]').forEach((input) => {
      input.style.setProperty("font-size", "16px", "important");
    });
    const send = document.getElementById("send");
    const input = document.getElementById("input");
    if (input) {
      let swipe;
      input.addEventListener("touchstart", (event) => {
        swipe = null;
        if (event.touches.length !== 1 || !input.isContentEditable
            || !window.getSelection()?.isCollapsed) return;
        const touch = event.touches[0];
        swipe = { id: touch.identifier, x: touch.clientX, y: touch.clientY,
          time: performance.now(), scrollTop: input.scrollTop, direction: null };
      }, { passive: true });
      input.addEventListener("touchmove", (event) => {
        if (!swipe) return;
        const touch = [...event.touches].find((touch) => touch.identifier === swipe.id);
        if (event.touches.length !== 1 || !touch || performance.now() - swipe.time > 600
            || !window.getSelection()?.isCollapsed) {
          swipe = null;
          return;
        }
        const dx = touch.clientX - swipe.x;
        const dy = touch.clientY - swipe.y;
        swipe.direction = null;
        if (Math.abs(dx) > 20 && Math.abs(dx) >= Math.abs(dy)) {
          swipe = null;
          return;
        }
        if (Math.abs(dy) < 10 || Math.abs(dy) < Math.abs(dx) * 2) return;
        const canScroll = dy < 0
          ? swipe.scrollTop + input.clientHeight < input.scrollHeight - 1
          : swipe.scrollTop > 1;
        if (canScroll || !event.cancelable) {
          swipe = null;
          return;
        }
        event.preventDefault();
        if (Math.abs(dy) >= 40) swipe.direction = dy < 0 ? "ArrowUp" : "ArrowDown";
      }, { passive: false });
      input.addEventListener("touchend", (event) => {
        const gesture = swipe;
        swipe = null;
        if (!gesture?.direction || event.touches.length
            || performance.now() - gesture.time > 600) return;
        input.dispatchEvent(new KeyboardEvent("keydown", {
          key: gesture.direction, bubbles: true, cancelable: true,
        }));
      });
      input.addEventListener("touchcancel", () => { swipe = null; });
    }
    if (send && input) {
      const interrupt = document.createElement("button");
      interrupt.id = "mobile-interrupt";
      interrupt.type = "button";
      interrupt.textContent = "■";
      interrupt.setAttribute("aria-label", "Interrupt turn");
      interrupt.title = "Interrupt turn";
      interrupt.hidden = true;
      interrupt.style.cssText = "flex:none;width:28px;height:28px;"
        + "font-size:14px;background:#c0392b;color:#fff";
      interrupt.addEventListener("pointerdown", (event) => event.preventDefault());
      interrupt.addEventListener("click", () => {
        input.dispatchEvent(new KeyboardEvent("keydown", {
          key: "Escape", bubbles: true, cancelable: true,
        }));
      });
      window.addEventListener("xedoc-session-activity", (event) => {
        interrupt.hidden = !event.detail.turnActive;
      });
      send.before(interrupt);
      const menu = document.createElement("div");
      menu.id = "mobile-send-menu";
      menu.popover = "manual";
      menu.role = "menu";
      menu.setAttribute("aria-label", "Message actions");
      menu.style.cssText = "position:fixed;inset:auto;margin:0;padding:4px;width:160px;"
        + "border:1px solid var(--border);border-radius:8px;background:var(--bg-prompt);"
        + "color:inherit;box-shadow:0 8px 24px #0008";
      send.setAttribute("aria-haspopup", "menu");
      send.setAttribute("aria-controls", menu.id);
      send.style.webkitTouchCallout = "none";
      send.style.userSelect = "none";
      for (const [label, key] of [["Send", "Enter"], ["Queue", "Tab"]]) {
        const item = document.createElement("button");
        item.type = "button";
        item.role = "menuitem";
        item.textContent = label;
        item.style.cssText = "display:block;width:100%;min-height:44px;text-align:left;"
          + "padding:8px 12px;font-size:16px;background:transparent;color:inherit";
        item.addEventListener("click", () => {
          menu.hidePopover();
          input.focus({ preventScroll: true });
          input.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
        });
        menu.append(item);
      }
      document.body.append(menu);
      let timer;
      let held = false;
      let start;
      const cancel = () => clearTimeout(timer);
      const show = () => {
        if (send.disabled) return;
        held = true;
        const rect = send.getBoundingClientRect();
        menu.style.right = `${Math.max(8, innerWidth - rect.right)}px`;
        menu.style.bottom = `${innerHeight - rect.top + 8}px`;
        menu.showPopover();
      };
      send.addEventListener("pointerdown", (event) => {
        if (!event.isPrimary || event.button !== 0 || send.disabled) return;
        cancel();
        held = false;
        start = [event.clientX, event.clientY];
        timer = setTimeout(show, 500);
      });
      send.addEventListener("pointermove", (event) => {
        if (start && Math.hypot(event.clientX - start[0], event.clientY - start[1]) > 10) cancel();
      });
      for (const type of ["pointerup", "pointercancel", "pointerleave"]) send.addEventListener(type, cancel);
      send.addEventListener("contextmenu", (event) => {
        event.preventDefault();
        cancel();
        show();
      });
      send.addEventListener("click", (event) => {
        if (!held) return;
        held = false;
        event.preventDefault();
        event.stopImmediatePropagation();
      }, true);
      menu.addEventListener("toggle", () => {
        send.setAttribute("aria-expanded", String(menu.matches(":popover-open")));
      });
      document.addEventListener("pointerdown", (event) => {
        if (!menu.contains(event.target) && event.target !== send) menu.hidePopover();
      }, true);
      document.addEventListener("keydown", (event) => {
        if (event.key !== "Escape" || !menu.matches(":popover-open")) return;
        event.preventDefault();
        event.stopImmediatePropagation();
        menu.hidePopover();
      }, true);
    }
    hostView = document.getElementById("host-view");
    lock = document.getElementById("sidebar-lock");
    sidebar = document.getElementById("sidebar");
    if (!hostView || !lock || !sidebar) return;
    const style = document.createElement("style");
    style.textContent = `
      #sidebar-toggle, #sidebar-toggle:hover, #sidebar-toggle:focus-visible { width: 2px; color: transparent; }
      #host-view { padding-left: 222px; }
      #host-view.sidebar-hidden { padding-left: 2px !important; }
      #sidebar { left: 2px; }
      #sidebar h2, #sidebar .sidebar-brand strong { font-size: 16px; }
      #sidebar #identity, #sidebar #host-name-button,
      .login-hostname, .host-candidate small, .project-search-empty,
      .loading-row, .session-state > .resume-session-running { font-size: 16px; }
      #sidebar button.workspace, #sidebar button.project { min-height: 44px; }
      #sidebar .workspace-remove, #sidebar .project-pin {
        width: 34px; height: 44px; opacity: 1; pointer-events: auto;
      }
      #sidebar-lock { display: none; }
      .login { width: min(100%, 360px); }
      input, select, textarea, [contenteditable="true"] { font-size: 16px !important; }
    `;
    document.head.append(style);
    for (const id of ["add-workspace", "new-project", "session-menu-button"]) {
      document.getElementById(id).textContent = "+";
    }
    document.querySelectorAll('input[name="username"]').forEach((input) => {
      input.setAttribute("autocapitalize", "none");
      input.setAttribute("autocorrect", "off");
    });
    const toggle = document.getElementById("sidebar-toggle");
    toggle.addEventListener("pointerenter", (event) => event.stopImmediatePropagation(), true);
    sidebar.addEventListener("pointerleave", (event) => event.stopImmediatePropagation(), true);
    sidebar.addEventListener("focusout", (event) => event.stopImmediatePropagation(), true);
    sidebar.addEventListener("click", (event) => {
      if (!docked && event.target.closest("button.project")) open(false);
    });
    toggle.addEventListener("click", (event) => {
      event.stopImmediatePropagation();
      open(!hostView.classList.contains("sidebar-open"));
    }, true);
    document.addEventListener("pointerdown", (event) => {
      if (!docked && !sidebar.contains(event.target)
        && !event.target.closest("#sidebar-toggle")) open(false);
    }, true);
    new MutationObserver(layout).observe(hostView, { attributes: true, attributeFilter: ["hidden"] });
    layout();
  }, { once: true });
})();
