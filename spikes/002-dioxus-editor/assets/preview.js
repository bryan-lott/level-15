// Preview glue: draw mermaid blocks, caching SVG by source so re-renders of the preview
// (which replace innerHTML on every keystroke) do not flash the diagrams.
mermaid.initialize({ startOnLoad: false, theme: "dark" });
const cache = new Map();
window.l15mermaid = async () => {
  const todo = [];
  document.querySelectorAll("#pv pre.mermaid").forEach((n) => {
    const src = n.textContent;
    if (cache.has(src)) { n.innerHTML = cache.get(src); n.dataset.processed = "true"; }
    else todo.push(n);
  });
  if (!todo.length) return;
  const srcs = todo.map((n) => n.textContent);
  try { await mermaid.run({ nodes: todo }); } catch (e) { return; }
  todo.forEach((n, i) => { if (n.querySelector("svg")) cache.set(srcs[i], n.innerHTML); });
};
