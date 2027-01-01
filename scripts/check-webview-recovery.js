// Called on successive debug viewport samples. Only acknowledge a visible
// reply once React has handled both clicks and restored the original layout.
function checkRecoveredSidebar(metrics) {
  if (metrics[2] !== 1) return metrics;
  const pending = metrics.slice();
  pending[2] = 0;
  const buttons = document.querySelectorAll('button[aria-controls="workbench-sidebar"]');
  if (document.hidden || buttons.length !== 1) return pending;
  const button = buttons[0];
  const state = button.getAttribute("aria-expanded");
  const box = button.getBoundingClientRect();
  const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
  if (!button.contains(hit) || !["true", "false"].includes(state)) return pending;
  const probe = window.__grokRecoveryProbe;
  if (!probe || probe.turn !== metrics[0]) {
    window.__grokRecoveryProbe = { turn: metrics[0], initial: state, changed: false };
    button.click();
    return pending;
  }
  if (!probe.changed && state !== probe.initial) {
    probe.changed = true;
    button.click();
    return pending;
  }
  return probe.changed && state === probe.initial ? metrics : pending;
}
