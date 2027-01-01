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
    const rect = row.getBoundingClientRect();
    if (rect.height > 0 && rect.bottom > clip.top && rect.top < clip.bottom) visible++;
  }
  return [
    turn, matches, visible, rows.length, root.querySelectorAll("*").length,
    Number(root.dataset.virtualized === "true"),
    Math.round(viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight),
  ];
}
