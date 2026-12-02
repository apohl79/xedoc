"use strict";

async function findInPluginFrame(frame, query, forward = true, startNewSearch = false) {
  if (!frame || frame.detached) throw new Error("Plugin panel is closed.");
  const result = await frame.executeJavaScript(`(${findInFrame.toString()})(${JSON.stringify({
    query, forward, startNewSearch,
  })})`);
  return result;
}

function findInFrame({ query, forward, startNewSearch }) {
  const highlightName = "xedoc-panel-find";
  const currentName = `${highlightName}-current`;
  const styles = document.getElementById("xedoc-panel-find-style");
  if (!styles) {
    const style = document.createElement("style");
    style.id = "xedoc-panel-find-style";
    style.textContent = `
      ::highlight(${highlightName}) { background: #ff9f1c; color: #111; }
      ::highlight(${currentName}) { background: #ffd166; color: #111; }
    `;
    document.head.append(style);
  }
  const state = window.__xedocPanelFind || { query: "", ranges: [], active: -1 };
  if (!query) {
    CSS.highlights?.delete(highlightName);
    CSS.highlights?.delete(currentName);
    window.__xedocPanelFind = { query: "", ranges: [], active: -1 };
    return { matches: 0, activeMatchOrdinal: 0 };
  }
  if (!CSS.highlights) return { matches: 0, activeMatchOrdinal: 0 };
  if (state.query !== query) {
    const escaped = query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const expression = new RegExp(escaped, "giu");
    const ranges = [];
    const textNodes = [];
    let text = "";
    let previousBlock = null;
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, {
      acceptNode(node) {
        return node.parentElement?.closest("script, style, noscript, textarea, input, [contenteditable=true]")
          ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
      },
    });
    while (walker.nextNode()) {
      const node = walker.currentNode;
      if (getComputedStyle(node.parentElement).visibility === "hidden") continue;
      const visibleRange = document.createRange();
      visibleRange.selectNodeContents(node);
      if (!visibleRange.getClientRects().length) continue;
      let block = node.parentElement;
      while (block && !/^(block|flow-root|flex|grid|table|list-item|inline-block|inline-flex|inline-grid|table-cell|table-caption)$/
        .test(getComputedStyle(block).display)) {
        block = block.parentElement;
      }
      if (previousBlock && block !== previousBlock) text += "\n";
      textNodes.push({ node, start: text.length, end: text.length + node.length });
      text += node.nodeValue;
      previousBlock = block;
    }
    for (const match of text.matchAll(expression)) {
      const start = textNodes.find((item) => match.index >= item.start && match.index < item.end);
      const endOffset = match.index + match[0].length;
      const end = textNodes.find((item) => endOffset > item.start && endOffset <= item.end);
      if (!start || !end) continue;
      const range = document.createRange();
      range.setStart(start.node, match.index - start.start);
      range.setEnd(end.node, endOffset - end.start);
      ranges.push(range);
    }
    state.query = query;
    state.ranges = ranges;
    state.active = -1;
    const matches = new Highlight();
    for (const range of ranges) matches.add(range);
    CSS.highlights.set(highlightName, matches);
  }
  if (state.ranges.length) {
    state.active = state.active < 0 || startNewSearch
      ? 0
      : (state.active + (forward ? 1 : -1) + state.ranges.length) % state.ranges.length;
    const activeRange = state.ranges[state.active];
    CSS.highlights.set(currentName, new Highlight(activeRange));
    activeRange.startContainer.parentElement?.scrollIntoView({ block: "center", inline: "nearest" });
  } else {
    state.active = -1;
    CSS.highlights.delete(currentName);
  }
  window.__xedocPanelFind = state;
  return { matches: state.ranges.length, activeMatchOrdinal: state.active + 1 };
}

module.exports = { findInPluginFrame };
