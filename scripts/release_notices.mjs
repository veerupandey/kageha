// The package builder runs this after staging the native bins and Vite build.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const workstation = process.argv[2] === "--workstation";
assert(process.argv.length === (workstation ? 4 : 3),
  "Usage: node scripts/release_notices.mjs [--workstation] <staged-release-directory>");
const repo = fileURLToPath(new URL("../", import.meta.url));
const release = path.resolve(process.argv.at(-1));
const viteReport = path.join(release, "share/kageha/webui/.vite/release-licenses.json");
const readJson = file => JSON.parse(fs.readFileSync(file, "utf-8"));

function rustDependencies() {
  const host = execFileSync("rustc", ["-vV"], { encoding: "utf-8" }).match(/^host: (\S+)$/m)?.[1];
  assert(host, "Cannot identify the release's Rust host target");
  const metadata = JSON.parse(execFileSync("cargo", [
    "metadata", "--locked", "--format-version", "1", "--filter-platform", host,
  ], { cwd: repo, encoding: "utf-8", maxBuffer: 32 * 1024 * 1024 }));
  const shippedBins = new Set(fs.readdirSync(path.join(release, "bin")));
  const roots = metadata.packages.filter(pkg => !pkg.source && pkg.targets.some(target =>
    target.kind.includes("bin") && shippedBins.has(target.name)));
  const requiredRoot = workstation ? "kageha-workspace" : "kageha-loop";
  assert(roots.some(pkg => pkg.name === requiredRoot), `Release Rust build is missing ${requiredRoot}`);

  const nodes = new Map(metadata.resolve.nodes.map(node => [node.id, node]));
  const pending = roots.map(pkg => pkg.id);
  const used = new Set();
  while (pending.length) {
    const id = pending.pop();
    if (used.has(id)) continue;
    used.add(id);
    for (const dep of nodes.get(id).deps) {
      if (dep.dep_kinds.some(kind => kind.kind !== "dev")) pending.push(dep.pkg);
    }
  }
  const packages = metadata.packages.filter(pkg => used.has(pkg.id) && pkg.source);
  const names = new Set(packages.map(pkg => pkg.name));
  assert(names.has("libsqlite3-sys"), "Release license graph is missing bundled SQLite");
  return { host, packages };
}

function rustNotices(pkg) {
  const dir = fs.realpathSync(path.dirname(pkg.manifest_path));
  const filenames = fs.readdirSync(dir, { withFileTypes: true })
    .filter(file => file.isFile() && /^(?:licen[cs]e|unlicense|copying|copyright|notice)(?:$|[-_.])/i.test(file.name))
    .map(file => file.name);
  if (pkg.license_file) filenames.push(pkg.license_file);
  const notices = [];
  for (const file of [...new Set(filenames)].sort()) {
    const absolute = path.resolve(dir, file);
    // A crate can name a license subdirectory. Keep all reads inside that crate.
    if (!absolute.startsWith(dir + path.sep) || !fs.existsSync(absolute)) continue;
    const resolved = fs.realpathSync(absolute);
    if (resolved.startsWith(dir + path.sep) && fs.statSync(resolved).isFile()) {
      notices.push([file, fs.readFileSync(resolved, "utf-8")]);
    }
  }
  return notices;
}

function licenseSections(name, version, license, source, notices) {
  const heading = `### ${name} ${version}`;
  const metadata = `${license || "See upstream package"} · [Source](${source})`;
  const sections = [heading, metadata];
  for (const [file, text] of notices) {
    const content = text.trim().split(/\r?\n/).map(line => `    ${line}`).join("\n");
    sections.push(file, content);
  }
  return sections.join("\n\n");
}

function frontendNotices(pkg) {
  if (pkg.text) return [["License notice", pkg.text]];
  if (pkg.name === "fastdom") {
    const readme = fs.readFileSync(path.join(repo, "frontend/node_modules/fastdom/README.md"), "utf-8");
    const [license] = readme.split(/^## License\s*$/m).slice(1);
    assert(license?.includes("Copyright"), "Missing the license in fastdom's README");
    return [["License section of the npm package README", license]];
  }
  if (pkg.name === "react-remove-scroll-bar" && pkg.version === "2.3.8") {
    const license = fs.readFileSync(path.join(repo, "scripts/release-licenses/react-remove-scroll-bar-MIT.txt"), "utf-8");
    const upstream = "https://github.com/theKashey/react-remove-scroll-bar/blob/7301c160fda44cb8cf2b9fdfde61efad35736196/LICENSE";
    return [[`[Upstream MIT license](${upstream}). The published npm package identifies its license as MIT.`, license]];
  }
  return [];
}

const { host, packages } = rustDependencies();
const intro = [
  "# Third-party notices",
  "Kageha's own code is covered by the accompanying MIT LICENSE. The packages listed here have their own licenses and copyright notices.",
];
const rust = packages.sort((a, b) => `${a.name}@${a.version}`.localeCompare(`${b.name}@${b.version}`, "en"))
  .map(pkg => {
    assert(pkg.source === "registry+https://github.com/rust-lang/crates.io-index", `Add an exact source link for ${pkg.name}`);
    const source = `https://crates.io/api/v1/crates/${pkg.name}/${pkg.version}/download`;
    return licenseSections(pkg.name, pkg.version, pkg.license, source, rustNotices(pkg));
  });
const rustInventory = [`## Rust package inventory (${host})`,
  "Resolved dependencies of the shipped binaries, including build dependencies and proc macros.", ...rust];
const output = path.join(release, "THIRD_PARTY_NOTICES.md");
if (workstation) {
  fs.writeFileSync(output, [...intro, ...rustInventory].join("\n\n") + "\n");
  process.exit(0);
}

function collectFrontendPackages() {
  if (fs.existsSync(viteReport)) return readJson(viteReport);
  const lock = readJson(path.join(repo, "frontend/package-lock.json"));
  const seen = new Map();
  for (const [key, meta] of Object.entries(lock.packages || {})) {
    if (!key.startsWith("node_modules/") || meta.dev || meta.extraneous) continue;
    const name = meta.name || key.replace(/^.*node_modules\//, "");
    const id = `${name}@${meta.version}`;
    if (seen.has(id)) continue;
    const dir = path.join(repo, "frontend", key);
    let text = "";
    if (fs.existsSync(dir)) {
      const lic = fs.readdirSync(dir).find(f => /^(?:licen[cs]e|copying|notice)/i.test(f));
      if (lic && fs.statSync(path.join(dir, lic)).isFile()) {
        text = fs.readFileSync(path.join(dir, lic), "utf-8");
      }
    }
    seen.set(id, { name, version: meta.version, identifier: meta.license || "", text });
  }
  return [...seen.values()].sort((a, b) => `${a.name}@${a.version}`.localeCompare(`${b.name}@${b.version}`, "en"));
}

const frontend = collectFrontendPackages();
intro.push(
  "The carousel embeds Adobe Source Serif 4 and Source Sans 3. Their notices are included as `OFL-SourceSerif4.txt` and `OFL-SourceSans3.txt`.",
);
const web = frontend.map(pkg => {
  const archive = `${pkg.name.split("/").at(-1)}-${pkg.version}.tgz`;
  const source = `https://registry.npmjs.org/${pkg.name}/-/${archive}`;
  return licenseSections(pkg.name, pkg.version, pkg.identifier, source, frontendNotices(pkg));
});
const sections = [...intro, ...rustInventory, "## Bundled frontend JavaScript", ...web];
fs.writeFileSync(output, sections.join("\n\n") + "\n");
if (fs.existsSync(viteReport)) fs.unlinkSync(viteReport);
