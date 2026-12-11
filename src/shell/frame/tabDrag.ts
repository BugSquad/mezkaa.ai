// Pure index arithmetic for dragging a project tab sideways.

// Final index of the dragged tab among the open tabs: the number of other tabs
// whose original centre lies left of the dragged tab's centre.
export function dropIndex(centers: number[], from: number, dx: number): number {
  const c = centers[from] + dx;
  let n = 0;
  centers.forEach((x, i) => { if (i !== from && x < c) n++; });
  return n;
}

// How far tab `i` moves sideways to make room while `from` is dragged to `to`.
export function shiftFor(i: number, from: number, to: number, width: number): number {
  if (i > from && i <= to) return -width;
  if (i < from && i >= to) return width;
  return 0;
}
