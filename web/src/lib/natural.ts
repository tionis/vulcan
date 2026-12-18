// Natural sort: numbers by value ("Setup 9" before "Setup 10"), case and
// accents second, as a file explorer sorts.

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

/** Compares `left` and `right` naturally; ties fall back to code points, so the order is total. */
export function naturalCompare(left: string, right: string): number {
  return collator.compare(left, right) || (left < right ? -1 : left > right ? 1 : 0);
}

/** `items` sorted naturally by `key`, as a new array. */
export function naturalSort<T>(items: readonly T[], key: (item: T) => string): T[] {
  return [...items].sort((left, right) => naturalCompare(key(left), key(right)));
}
