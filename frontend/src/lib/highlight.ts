// Shared lazy-loaded syntax highlighter (0 KB in initial bundle)
let hljsPromise: Promise<typeof import("highlight.js/lib/core")["default"]> | null = null;

export async function loadHighlighter() {
  if (!hljsPromise) {
    hljsPromise = (async () => {
      const [{ default: hljs }, ts, js, py, rs, bash, json, css, xml, sql, md, yaml] =
        await Promise.all([
          import("highlight.js/lib/core"),
          import("highlight.js/lib/languages/typescript"),
          import("highlight.js/lib/languages/javascript"),
          import("highlight.js/lib/languages/python"),
          import("highlight.js/lib/languages/rust"),
          import("highlight.js/lib/languages/bash"),
          import("highlight.js/lib/languages/json"),
          import("highlight.js/lib/languages/css"),
          import("highlight.js/lib/languages/xml"),
          import("highlight.js/lib/languages/sql"),
          import("highlight.js/lib/languages/markdown"),
          import("highlight.js/lib/languages/yaml"),
        ]);
      hljs.registerLanguage("typescript", ts.default);
      hljs.registerLanguage("ts", ts.default);
      hljs.registerLanguage("tsx", ts.default);
      hljs.registerLanguage("javascript", js.default);
      hljs.registerLanguage("js", js.default);
      hljs.registerLanguage("jsx", js.default);
      hljs.registerLanguage("mjs", js.default);
      hljs.registerLanguage("cjs", js.default);
      hljs.registerLanguage("python", py.default);
      hljs.registerLanguage("py", py.default);
      hljs.registerLanguage("rust", rs.default);
      hljs.registerLanguage("rs", rs.default);
      hljs.registerLanguage("bash", bash.default);
      hljs.registerLanguage("sh", bash.default);
      hljs.registerLanguage("zsh", bash.default);
      hljs.registerLanguage("shell", bash.default);
      hljs.registerLanguage("json", json.default);
      hljs.registerLanguage("css", css.default);
      hljs.registerLanguage("html", xml.default);
      hljs.registerLanguage("xml", xml.default);
      hljs.registerLanguage("svg", xml.default);
      hljs.registerLanguage("sql", sql.default);
      hljs.registerLanguage("markdown", md.default);
      hljs.registerLanguage("md", md.default);
      hljs.registerLanguage("yaml", yaml.default);
      hljs.registerLanguage("yml", yaml.default);
      return hljs;
    })();
  }
  return hljsPromise;
}

const EXT_TO_LANG: Record<string, string> = {
  py: "python",
  ts: "typescript",
  tsx: "typescript",
  mts: "typescript",
  cts: "typescript",
  js: "javascript",
  jsx: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  rs: "rust",
  sh: "bash",
  bash: "bash",
  zsh: "bash",
  json: "json",
  css: "css",
  html: "html",
  htm: "html",
  xml: "xml",
  sql: "sql",
  yaml: "yaml",
  yml: "yaml",
  md: "markdown",
  markdown: "markdown",
};

export function languageForPath(path: string): string | null {
  const ext = path.split(".").pop()?.toLowerCase() ?? "";
  return EXT_TO_LANG[ext] ?? null;
}
