// Called on successive debug viewport samples. Only acknowledge a visible
// reply once React has handled both clicks and restored the original layout.
function checkRecoveredSidebar(metrics) {
  if (metrics[2] !== 1) return metrics;
  // The debug transport only carries seven integers. Negative visibility
  // identifies a blocked interaction without masking an offscreen reply.
  const pending = (reason) => [metrics[0], metrics[1], reason, ...metrics.slice(3)];
  function clickable(button) {
    const box = button.getBoundingClientRect();
    const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
    return !button.disabled && box.width > 0 && box.height > 0 && button.contains(hit);
  }
  if (document.hidden) return pending(-1);
  // The disposable profile has completed setup but has never seen the
  // optional product tour. Use its real Skip button, never click through it.
  const skip = document.querySelector('.product-tutorial[role="dialog"] button.product-tutorial__skip');
  if (skip) {
    if (clickable(skip)) skip.click();
    return pending(-2);
  }
  const buttons = document.querySelectorAll('button[aria-controls="workbench-sidebar"]');
  if (buttons.length !== 1) return pending(-3);
  const button = buttons[0];
  const state = button.getAttribute("aria-expanded");
  if (!clickable(button) || !["true", "false"].includes(state)) return pending(-4);
  const probe = window.__grokRecoveryProbe;
  if (!probe || probe.turn !== metrics[0]) {
    window.__grokRecoveryProbe = { turn: metrics[0], initial: state, changed: false };
    button.click();
    return pending(-5);
  }
  if (!probe.changed) {
    if (state === probe.initial) return pending(-5);
    probe.changed = true;
    button.click();
    return pending(-6);
  }
  return state === probe.initial ? metrics : pending(-6);
}
