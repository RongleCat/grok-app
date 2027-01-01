// Evaluated only by a debug build with the desktop-viewport-test feature.
function measureReply(turn) {
  const root = document.querySelector(".lobe-chat__inner");
  const viewport = root?.closest(".lobe-chat__scroll");
  if (!viewport) return [turn, 0, 0, 0, 0, 0, 0];
  const clip = viewport.getBoundingClientRect();
  const marker = "Round " + turn + " ready";
  const rows = root.querySelectorAll("[data-message-id]");
  let matches = 0;
  let visible = 0;
  for (const row of rows) {
    if (!row.innerText.includes(marker) || !row.getClientRects().length) continue;
    matches++;
    // A tall preview can intersect the viewport while its conclusion is
    // still below the fold. On Windows require the settled, collapsed card,
    // the full-text file and the actual last line to be visible together.
    const spill = row.querySelector('[data-testid="long-assistant-spill"]');
    if (spill && row.innerText.includes("Round " + turn + " build log")) {
      const ending = spill.querySelector('[data-testid="long-assistant-ending"]');
      if (!ending || !spill.querySelector('button[aria-expanded="false"]') ||
          !spill.querySelector(".lobe-chat-atts") || !ending.innerText.includes(marker)) continue;
      const walker = document.createTreeWalker(ending, NodeFilter.SHOW_TEXT);
      for (let text = walker.nextNode(); text; text = walker.nextNode()) {
        const offset = text.data.indexOf(marker);
        if (offset === -1) continue;
        const range = document.createRange();
        range.setStart(text, offset);
        range.setEnd(text, offset + marker.length);
        const last = range.getBoundingClientRect();
        if (last.height > 0 && last.top >= clip.top - 1 && last.bottom <= clip.bottom + 1) visible++;
        break;
      }
      continue;
    }
    const rect = row.getBoundingClientRect();
    if (rect.height > 0 && rect.bottom > clip.top && rect.top < clip.bottom) visible++;
  }
  return [
    turn, matches, visible, rows.length, root.querySelectorAll("*").length,
    Number(root.dataset.virtualized === "true"),
    Math.round(viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight),
  ];
}
