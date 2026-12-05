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
const frontendDir = path.join(repo, "frontend");
const readJson = file => JSON.parse(fs.readFileSync(file, "utf-8"));

function rustDependencies() {
  const host = execFileSync("rustc", ["-vV"], { encoding: "utf-8" }).match(/^host: (\S+)$/m)?.[1];
  assert(host, "Cannot identify the release's Rust host target");
  const target = process.env.CARGO_BUILD_TARGET || host;
  const cargo = args => execFileSync("cargo", args, { cwd: repo, encoding: "utf-8", maxBuffer: 32 * 1024 * 1024 });
  const metadata = JSON.parse(cargo([
    "metadata", "--locked", "--format-version", "1", "--filter-platform", target,
  ]));
  const shippedBins = new Set(fs.readdirSync(path.join(release, "bin")));
  const macHelper = path.join(release, "share/kageha/macos/Kageha Computer.app/Contents/MacOS/kageha-computer");
  if (fs.existsSync(macHelper)) shippedBins.add("kageha-computer");
  const roots = metadata.packages.filter(pkg => !pkg.source && pkg.targets.some(target =>
    target.kind.includes("bin") && shippedBins.has(target.name)));
  const requiredRoot = workstation ? "kageha-workspace" : "kageha-loop";
  assert(roots.some(pkg => pkg.name === requiredRoot), `Release Rust build is missing ${requiredRoot}`);

  // Cargo metadata resolves features for the whole workspace. Match the selected
  // package groups from the archive build, including its separate computer build.
  const desktop = pkg => pkg.name === "kageha-computer";
  const used = new Set();
  for (const group of [roots.filter(pkg => !desktop(pkg)), roots.filter(desktop)]) {
    if (!group.length) continue;
    const tree = cargo(["tree", "--locked", "--color", "never", "--target", target,
      "--edges", "normal,build", "--prefix", "none", "--format", "{p}",
      ...group.flatMap(pkg => ["-p", pkg.name])]);
    for (const [, name, version] of tree.matchAll(/^(\S+) v(\S+)/gm)) {
      used.add(`${name}@${version}`);
    }
  }
  const byVersion = new Map(metadata.packages.map(pkg => [`${pkg.name}@${pkg.version}`, pkg]));
  const packages = [...used].map(id => {
    const pkg = byVersion.get(id);
    assert(pkg, `Missing Cargo metadata for ${id}`);
    return pkg;
  }).filter(pkg => pkg.source);
  const names = new Set(packages.map(pkg => pkg.name));
  assert(names.has("libsqlite3-sys"), "Release license graph is missing bundled SQLite");
  return { target, packages };
}

function rustNotices(pkg) {
  const dir = fs.realpathSync(path.dirname(pkg.manifest_path));
  const filenames = fs.readdirSync(dir, { withFileTypes: true })
    .filter(file => file.isFile() && /^(?:licen[cs]e|unlicense|copying|copyright|notice)(?:$|[-_.])/i.test(file.name))
    .map(file => file.name);
  if (pkg.license_file) filenames.push(pkg.license_file);
  if (pkg.name === "rquickjs-sys") filenames.push("quickjs/LICENSE");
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
  if (pkg.name === "react-remove-scroll-bar" && pkg.version === "2.3.8") {
    const license = fs.readFileSync(path.join(repo, "scripts/release-licenses/react-remove-scroll-bar-MIT.txt"), "utf-8");
    const upstream = "https://github.com/theKashey/react-remove-scroll-bar/blob/7301c160fda44cb8cf2b9fdfde61efad35736196/LICENSE";
    return [[`[Upstream MIT license](${upstream}). The published npm package identifies its license as MIT.`, license]];
  }
  return [];
}

const { target, packages } = rustDependencies();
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
const rustInventory = [`## Rust package inventory (${target})`,
  "Resolved dependencies of the shipped binaries, including build dependencies and proc macros. For crates without separate notice text below, see the linked source package.",
  ...rust];
const output = path.join(release, "THIRD_PARTY_NOTICES.md");
if (workstation) {
  fs.writeFileSync(output, [...intro, ...rustInventory].join("\n\n") + "\n");
  process.exit(0);
}

const frontend = readJson(viteReport);
const npm = new Map(Object.entries(readJson(path.join(frontendDir, "package-lock.json")).packages)
  .filter(([location, pkg]) => location && pkg.resolved)
  .map(([location, pkg]) => [`${location.split("node_modules/").at(-1)}@${pkg.version}`, pkg.resolved]));
function npmSource(pkg) {
  const source = npm.get(`${pkg.name}@${pkg.version}`);
  assert(source, `Missing the exact npm archive for ${pkg.name}@${pkg.version}`);
  return source;
}

intro.push("The carousel embeds Adobe Source Serif 4 and Source Sans 3. Their licenses are in the accompanying `OFL-SourceSerif4.txt` and `OFL-SourceSans3.txt`.");
const web = frontend.map(pkg => {
  const notices = frontendNotices(pkg);
  assert(notices.length, `Missing bundled license text for ${pkg.name}@${pkg.version}`);
  return licenseSections(pkg.name, pkg.version, pkg.identifier, npmSource(pkg), notices);
});

const sections = [...intro, ...rustInventory, "## Bundled frontend JavaScript", ...web];
fs.writeFileSync(output, sections.join("\n\n") + "\n");
fs.unlinkSync(viteReport);
