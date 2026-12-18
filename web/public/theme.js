// Applies the reader's colour theme before the first paint, so a dark page
// never flashes light. Loaded as a blocking external script: the app's
// Content-Security-Policy allows no inline script. Mirrors src/lib/theme.ts.
(function () {
  var root = document.documentElement;
  var theme = null;
  try {
    theme = localStorage.getItem("vulcan.theme");
  } catch (error) {
    // Storage may be refused; the system's scheme applies.
  }
  if (theme === "light" || theme === "dark") root.setAttribute("data-theme", theme);
  var dark =
    theme === "dark" ||
    (theme !== "light" &&
      window.matchMedia &&
      window.matchMedia("(prefers-color-scheme: dark)").matches);
  root.classList.add(dark ? "theme-dark" : "theme-light");
})();
