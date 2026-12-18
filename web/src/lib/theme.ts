// The colour theme: the system's unless the person chose one. `public/theme.js`
// applies the stored choice before the first paint; this keeps it current.

export type Theme = "system" | "light" | "dark";

const KEY = "vulcan.theme";

export function storedTheme(): Theme {
  const value = localStorage.getItem(KEY);
  return value === "light" || value === "dark" ? value : "system";
}

/** Whether `theme` shows dark, given whether the system prefers dark. */
export function isDark(theme: Theme, systemDark: boolean): boolean {
  return theme === "dark" || (theme === "system" && systemDark);
}

const systemQuery = (): MediaQueryList => window.matchMedia("(prefers-color-scheme: dark)");

/** Marks the document with the scheme shown (`theme-dark` or `theme-light`, as Obsidian does). */
function mark(theme: Theme): void {
  const dark = isDark(theme, systemQuery().matches);
  for (const element of [document.documentElement, document.body]) {
    element.classList.toggle("theme-dark", dark);
    element.classList.toggle("theme-light", !dark);
  }
}

export function applyTheme(theme: Theme): void {
  if (theme === "system") {
    delete document.documentElement.dataset.theme;
    localStorage.removeItem(KEY);
  } else {
    document.documentElement.dataset.theme = theme;
    localStorage.setItem(KEY, theme);
  }
  mark(theme);
}

/** Follows the system's scheme while the theme is `system`; returns the cleanup. */
export function followSystem(current: () => Theme): () => void {
  const query = systemQuery();
  const changed = (): void => mark(current());
  query.addEventListener("change", changed);
  return () => query.removeEventListener("change", changed);
}

/** The next theme of the toggle: system, then light, then dark. */
export function nextTheme(theme: Theme): Theme {
  return theme === "system" ? "light" : theme === "light" ? "dark" : "system";
}
