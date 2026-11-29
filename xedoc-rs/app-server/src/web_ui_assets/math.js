"use strict";

window.XedocMath = {
  render(root) {
    for (const element of root.querySelectorAll(".history-math:not([data-math-rendered])")) {
      const source = element.textContent;
      element.dataset.mathRendered = "true";
      if (source.length > 16384) continue;
      try {
        element.innerHTML = katex.renderToString(source, {
          output: "mathml",
          displayMode: element.dataset.math === "display",
          trust: false,
          throwOnError: true,
          strict: "ignore",
          maxExpand: 1000,
          maxSize: 20,
        });
      } catch {
        element.textContent = source;
      }
    }
  },
};
