"use strict";
(() => {
  const button = document.getElementById("host-actions-button");
  const menu = document.getElementById("navigation");
  const items = () => [...menu.querySelectorAll("button")].filter((item) => !item.hidden && !item.disabled);

  menu.addEventListener("toggle", (event) => {
    const open = event.newState === "open";
    button.setAttribute("aria-expanded", String(open));
    if (!open) {
      menu.style.visibility = "hidden";
      return;
    }
    const anchor = button.getBoundingClientRect();
    const bounds = menu.getBoundingClientRect();
    menu.style.left = `${Math.max(8, Math.min(anchor.right - bounds.width, innerWidth - bounds.width - 8))}px`;
    menu.style.top = `${Math.max(8, Math.min(anchor.bottom + 4, innerHeight - bounds.height - 8))}px`;
    menu.style.visibility = "visible";
    items()[0]?.focus({ focusVisible: button.matches(":focus-visible") });
  });
  menu.addEventListener("click", (event) => {
    if (event.target.closest("button")) menu.hidePopover();
  });
  menu.addEventListener("keydown", (event) => {
    if (event.key === "Tab") {
      menu.hidePopover();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const buttons = items();
    if (!buttons.length) return;
    const index = buttons.indexOf(document.activeElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1
      : (index + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length;
    buttons[next].focus();
  });
  menu.addEventListener("pointermove", (event) => {
    if (event.pointerType !== "touch") event.target.closest("button")?.focus();
  });
  window.addEventListener("resize", () => menu.hidePopover());
  window.addEventListener("blur", () => menu.hidePopover());
})();
