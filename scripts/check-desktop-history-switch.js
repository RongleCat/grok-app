// Only in the two-chat disposable desktop fixture. Turn zero selects
// the second history. No titles, text or session IDs leave the WebView.
function checkHistorySwitch(metrics) {
  const [turn, , visible, rows, , virtualized, gap] = metrics;
  const wait = reason => [turn, metrics[1], reason, ...metrics.slice(3)];
  function clickable(el) {
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0 && !el.disabled &&
      el.contains(document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2));
  }
  if (document.hidden) return wait(-1);
  const skip = document.querySelector('.product-tutorial[role="dialog"] button.product-tutorial__skip');
  const expand = document.querySelector('button[aria-controls="workbench-sidebar"][aria-expanded="false"]');
  if (skip || expand) {
    const button = skip || expand;
    if (clickable(button)) button.click();
    return wait(-2);
  }
  const chats = [...document.querySelectorAll('.tree-l3[data-session-id]')].filter(clickable);
  const active = chats.find(el => el.classList.contains("tree-l3--active"));
  if (chats.length !== 2 || !active) return wait(-3);
  if (!window.__grokHistoryProbe) {
    if (!turn || visible !== 1) return wait(-4);
    window.__grokHistoryProbe = { main: active.dataset.sessionId };
  }
  const probe = window.__grokHistoryProbe;
  const target = chats.find(el => (el.dataset.sessionId === probe.main) === (turn !== 0));
  if (target !== active) {
    if (target && probe.pending !== turn) {
      probe.pending = turn;
      target.click();
    }
    return wait(-5);
  }
  if (visible !== 1 || !virtualized || rows >= 100 || Math.abs(gap) > 4) return wait(-6);
  const text = document.querySelector(".lobe-chat__inner").innerText;
  if (turn ? text.includes("Round 0 ready") : /Round [1-9]\d* (ready|build log)/.test(text)) {
    return wait(-7);
  }
  probe.pending = null;
  return metrics;
}
