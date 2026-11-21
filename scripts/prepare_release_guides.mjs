// Keep the packaged guides usable without shipping the source tree or private notes.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const [bundlePath, mode] = process.argv.slice(2);
if (!bundlePath || (mode && mode !== '--check')) {
  throw new Error('Usage: node scripts/prepare_release_guides.mjs BUNDLE [--check]');
}
const bundle = path.resolve(bundlePath);
const checkout = fileURLToPath(new URL('../', import.meta.url));
const repository = 'veerupandey/kageha';
const guideDirs = new Set(['docs', 'crates', 'integrations']);

function git(...args) {
  return execFileSync('git', ['-C', checkout, ...args], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
}

function publicRevision() {
  if (process.env.GITHUB_REPOSITORY === repository && process.env.GITHUB_SHA === git('rev-parse', 'HEAD')) {
    return process.env.GITHUB_SHA;
  }
  try {
    const origin = git('remote', 'get-url', 'origin');
    if (origin === `https://github.com/${repository}.git` || origin === `https://github.com/${repository}` ||
        origin === `git@github.com:${repository}.git`) {
      return git('rev-parse', '--verify', 'refs/remotes/origin/main^{commit}');
    }
  } catch {
    // Local builds can still make their bundled documentation self-contained.
  }
  return null;
}

const revision = mode === '--check' ? null : publicRevision();
const publicPaths = new Set(revision ? git('ls-tree', '-r', '--name-only', '-z', revision).split('\0') : []);
const linkPattern = /(?<!\\)(!?)\[([^\[\]\r\n]*)\]\(([^\s()<>]+)(\s+["'][^\r\n)]*["'])?\)/g;

function prepareGuide(relative, text) {
  let fence = '';
  return text.split(/(?<=\n)/).map(line => {
    const marker = /^ {0,3}(`{3,}|~{3,})([^\r\n]*)/.exec(line);
    if (marker) {
      if (!fence) fence = marker[1];
      else if (marker[1][0] === fence[0] && marker[1].length >= fence.length && !marker[2].trim()) fence = '';
      return line;
    }
    if (fence) return line;
    return line.replace(linkPattern, (link, image, label, destination, title = '') => {
      if (/^(?:[a-z][a-z\d+.-]*:|[\/#])/i.test(destination)) return link;
      const suffixAt = destination.search(/[?#]/);
      const local = suffixAt === -1 ? destination : destination.slice(0, suffixAt);
      const suffix = suffixAt === -1 ? '' : destination.slice(suffixAt);
      const target = path.posix.normalize(path.posix.join(path.posix.dirname(relative), decodeURIComponent(local)));
      if (!target.startsWith('../') && target !== '..' && fs.existsSync(path.join(bundle, target))) return link;
      if (mode === '--check') throw new Error(`${relative} links to missing package path ${destination}`);
      if (!publicPaths.has(target)) return label;
      const encoded = target.split('/').map(encodeURIComponent).join('/');
      const base = image
        ? `https://raw.githubusercontent.com/${repository}/${revision}`
        : `https://github.com/${repository}/blob/${revision}`;
      return `${image}[${label}](${base}/${encoded}${suffix}${title})`;
    });
  }).join('');
}

for (const file of fs.readdirSync(bundle, { recursive: true, withFileTypes: true })) {
  if (!file.isFile() || !file.name.endsWith('.md')) continue;
  const fullPath = path.join(file.parentPath, file.name);
  const relative = path.relative(bundle, fullPath);
  if (relative !== 'README.md' && relative !== 'SECURITY.md' && !guideDirs.has(relative.split(path.sep)[0])) continue;
  const original = fs.readFileSync(fullPath, 'utf8');
  const prepared = prepareGuide(relative, original);
  if (prepared !== original) fs.writeFileSync(fullPath, prepared);
}
