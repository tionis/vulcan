// Scroll spy: which heading of the outline the reader is in.

/**
 * The id of the heading the reader is in: the last whose top (relative to
 * the viewport) is at or above `offset`, else the first. Scrolled to the
 * end (`end`, the viewport's height), the last heading on screen, since
 * the headings of a short last section never reach the offset. `null`
 * without headings.
 */
export function activeHeading(
  tops: readonly { id: string; top: number }[],
  offset: number,
  end: number | null = null,
): string | null {
  if (end !== null) {
    const shown = tops.filter(({ top }) => top < end);
    if (shown.length > 0) return shown[shown.length - 1]!.id;
  }
  let active: string | null = tops[0]?.id ?? null;
  for (const { id, top } of tops) {
    if (top <= offset) active = id;
    else break;
  }
  return active;
}

/**
 * Follows the headings `ids` below `root` as the page scrolls, calling
 * `onchange` with the active one; returns the cleanup.
 */
export function spyHeadings(
  root: ParentNode,
  ids: readonly string[],
  onchange: (id: string | null) => void,
  offset = 96,
): () => void {
  let frame = 0;
  let last: string | null | undefined;
  const measure = (): void => {
    frame = 0;
    const tops = ids.flatMap((id) => {
      const element = root.querySelector(`#${CSS.escape(id)}`);
      // A heading without layout (hidden, or in a folded callout) has no place to be in.
      return element instanceof HTMLElement && !element.hidden && element.getClientRects().length > 0
        ? [{ id, top: element.getBoundingClientRect().top }]
        : [];
    });
    const atEnd =
      window.scrollY > 0 &&
      window.innerHeight + window.scrollY >= document.documentElement.scrollHeight - 2;
    const active = activeHeading(tops, offset, atEnd ? window.innerHeight : null);
    if (active !== last) {
      last = active;
      onchange(active);
    }
  };
  const schedule = (): void => {
    if (frame === 0) frame = requestAnimationFrame(measure);
  };
  window.addEventListener("scroll", schedule, { passive: true });
  window.addEventListener("resize", schedule, { passive: true });
  schedule();
  return () => {
    window.removeEventListener("scroll", schedule);
    window.removeEventListener("resize", schedule);
    if (frame !== 0) cancelAnimationFrame(frame);
  };
}
