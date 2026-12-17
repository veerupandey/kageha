// Automated tests for install.sh (OS detection, release resolution, SHA-256,
// path-traversal protection, upgrade, CLI wrapper, and uninstall).
import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import { once } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const installScript = path.join(repoRoot, 'install.sh');

function runInstaller(args, extraEnv = {}) {
  return spawnSync('sh', [installScript, ...args], {
    encoding: 'utf8',
    env: {
      PATH: process.env.PATH,
      HOME: extraEnv.HOME || process.env.HOME,
      NO_COLOR: '1',
      ...extraEnv,
    },
  });
}

function runInstallerAsync(args, extraEnv = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn('sh', [installScript, ...args], {
      env: {
        PATH: process.env.PATH,
        HOME: extraEnv.HOME || process.env.HOME,
        NO_COLOR: '1',
        ...extraEnv,
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', chunk => { stdout += chunk; });
    child.stderr.on('data', chunk => { stderr += chunk; });
    child.on('error', reject);
    child.on('close', status => resolve({ status, stdout, stderr }));
  });
}
function sha256File(filePath) {
  return crypto.createHash('sha256').update(fs.readFileSync(filePath)).digest('hex');
}

function createFakeBundleArchive(workDir, target, versionTag) {
  const rootName = `kageha-${target}`;
  const stage = path.join(workDir, `stage-${versionTag}`);
  const bundleDir = path.join(stage, rootName);
  fs.mkdirSync(path.join(bundleDir, 'bin'), { recursive: true });
  fs.writeFileSync(
    path.join(bundleDir, 'RELEASE-INFO'),
    `revision=0000000000000000000000000000000000000000\ntag=${versionTag}\ntarget=${target}\ncheckout=clean\n`,
  );
  const kagehaBin = path.join(bundleDir, 'bin', 'kageha');
  fs.writeFileSync(
    kagehaBin,
    `#!/bin/sh\nprintf 'mock-kageha %s (%s)\\n' "$*" "${versionTag}"\n`,
    { mode: 0o755 },
  );
  const startBin = path.join(bundleDir, 'start');
  fs.writeFileSync(
    startBin,
    `#!/bin/sh\nset -eu\ncase "\${1:-start}" in\n  doctor) printf 'doctor-ok %s\\n' "${versionTag}" ;;\n  token) printf 'mock-token-%s\\n' "${versionTag}" ;;\n  *) printf 'start-%s %s\\n' "\${1:-start}" "${versionTag}" ;;\nesac\n`,
    { mode: 0o755 },
  );

  const archivePath = path.join(workDir, `${rootName}-${versionTag}.tar.gz`);
  execFileSync('tar', ['-czf', archivePath, '-C', stage, rootName]);
  const digest = sha256File(archivePath);
  const shaPath = `${archivePath}.sha256`;
  fs.writeFileSync(shaPath, `${digest}  ${rootName}.tar.gz\n`);
  return { archivePath, shaPath, digest };
}

test('install.sh --help prints usage and exits 0', () => {
  const res = runInstaller(['--help']);
  assert.equal(res.status, 0, res.stderr);
  assert.match(res.stdout, /Usage: install\.sh/);
  assert.match(res.stdout, /--from-source/);
  assert.match(res.stdout, /--uninstall/);
});

test('OS and architecture detection covers macOS, Rosetta, Linux, glibc, and Windows', () => {
  // Apple silicon macOS
  let res = runInstaller(['--check-only'], {
    KAGEHA_TEST_OS: 'Darwin',
    KAGEHA_TEST_ARCH: 'arm64',
  });
  assert.equal(res.status, 0, res.stderr);
  assert.match(res.stdout, /Detected platform: macos-arm64/);
  assert.match(res.stdout, /Prebuilt releases are available for macos-arm64/);

  // Apple silicon macOS running under Rosetta 2
  res = runInstaller(['--check-only'], {
    KAGEHA_TEST_OS: 'Darwin',
    KAGEHA_TEST_ARCH: 'x86_64',
    KAGEHA_TEST_ROSETTA: '1',
  });
  assert.equal(res.status, 0, res.stderr);
  assert.match(res.stdout, /Rosetta 2/);
  assert.match(res.stdout, /Detected platform: macos-arm64/);

  // Intel macOS -> advises --from-source
  res = runInstaller(['--check-only'], {
    KAGEHA_TEST_OS: 'Darwin',
    KAGEHA_TEST_ARCH: 'x86_64',
    KAGEHA_TEST_ROSETTA: '0',
  });
  assert.equal(res.status, 0, res.stderr);
  assert.match(res.stdout, /Detected platform: macos-x64/);
  assert.match(res.stderr, /No prebuilt release for macos-x64/);

  // Linux x64 with glibc 2.39 -> no glibc warning
  res = runInstaller(['--check-only'], {
    KAGEHA_TEST_OS: 'Linux',
    KAGEHA_TEST_ARCH: 'x86_64',
    KAGEHA_TEST_GLIBC: '2.39',
  });
  assert.equal(res.status, 0, res.stderr);
  assert.match(res.stdout, /Detected platform: linux-x64/);
  assert.match(res.stdout, /glibc 2\.39/);

  // Linux x64 with older glibc 2.35 -> emits warning
  res = runInstaller(['--check-only'], {
    KAGEHA_TEST_OS: 'Linux',
    KAGEHA_TEST_ARCH: 'x86_64',
    KAGEHA_TEST_GLIBC: '2.35',
  });
  assert.equal(res.status, 0, res.stderr);
  assert.match(res.stderr, /Detected glibc 2\.35/);

  // Linux ARM64 -> advises --from-source
  res = runInstaller(['--check-only'], {
    KAGEHA_TEST_OS: 'Linux',
    KAGEHA_TEST_ARCH: 'aarch64',
    KAGEHA_TEST_GLIBC: '2.39',
  });
  assert.equal(res.status, 0, res.stderr);
  assert.match(res.stdout, /Detected platform: linux-arm64/);
  assert.match(res.stderr, /No prebuilt release for linux-arm64/);

  // Windows Git Bash -> exits non-zero with WSL2 guidance
  res = runInstaller(['--check-only'], {
    KAGEHA_TEST_OS: 'MINGW64_NT-10.0',
    KAGEHA_TEST_ARCH: 'x86_64',
  });
  assert.notEqual(res.status, 0);
  assert.match(res.stderr, /Native Windows builds are not available yet/);
  assert.match(res.stderr, /WSL2/);
});

test('end-to-end download, SHA-256 verification, install, upgrade, CLI wrapper, and uninstall', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'kageha-inst-e2e-'));
  try {
    const fakeHome = path.join(tmp, 'home');
    const installDir = path.join(tmp, 'install dir');
    const binDir = path.join(tmp, 'bin');
    const dataDir = path.join(fakeHome, '.kageha-local');
    fs.mkdirSync(dataDir, { recursive: true });
    fs.writeFileSync(path.join(dataDir, 'keep.txt'), 'user-data');

    const v1 = createFakeBundleArchive(tmp, 'linux-x64', 'v0.2.0');
    const v2 = createFakeBundleArchive(tmp, 'linux-x64', 'v0.2.1');

    const server = http.createServer((req, res) => {
      const base = `http://127.0.0.1:${server.address().port}`;
      if (req.url === '/repos/test/kageha/releases/latest') {
        // Simulate prerelease-only repo so installer tests fallback to /releases.
        res.writeHead(404, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ message: 'Not Found' }));
        return;
      }
      if (req.url === '/repos/test/kageha/releases?per_page=15') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify([
            {
              tag_name: 'v9.9.9-draft',
              draft: true,
              prerelease: false,
              assets: [
                { browser_download_url: `${base}/dl/draft/kageha-linux-x64.tar.gz` },
                { browser_download_url: `${base}/dl/draft/kageha-linux-x64.tar.gz.sha256` },
              ],
            },
            {
              tag_name: 'v0.2.0',
              draft: false,
              prerelease: true,
              assets: [
                { browser_download_url: `${base}/dl/v0.2.0/kageha-linux-x64.tar.gz` },
                { browser_download_url: `${base}/dl/v0.2.0/kageha-linux-x64.tar.gz.sha256` },
              ],
            },
          ]),
        );
        return;
      }
      if (req.url === '/repos/test/kageha/releases/tags/v0.2.1') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify({
            tag_name: 'v0.2.1',
            draft: false,
            prerelease: false,
            assets: [
              { browser_download_url: `${base}/dl/v0.2.1/kageha-linux-x64.tar.gz` },
              { browser_download_url: `${base}/dl/v0.2.1/kageha-linux-x64.tar.gz.sha256` },
            ],
          }),
        );
        return;
      }
      const files = {
        '/dl/v0.2.0/kageha-linux-x64.tar.gz': v1.archivePath,
        '/dl/v0.2.0/kageha-linux-x64.tar.gz.sha256': v1.shaPath,
        '/dl/v0.2.1/kageha-linux-x64.tar.gz': v2.archivePath,
        '/dl/v0.2.1/kageha-linux-x64.tar.gz.sha256': v2.shaPath,
      };
      if (files[req.url]) {
        res.writeHead(200);
        res.end(fs.readFileSync(files[req.url]));
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const apiBase = `http://127.0.0.1:${server.address().port}`;

    try {
      const baseEnv = {
        HOME: fakeHome,
        KAGEHA_API_BASE: apiBase,
        KAGEHA_REPO: 'test/kageha',
        KAGEHA_TEST_OS: 'Linux',
        KAGEHA_TEST_ARCH: 'x86_64',
        KAGEHA_TEST_GLIBC: '2.39',
      };

      // 1. Install latest (falls back to v0.2.0 prerelease, skips draft)
      let res = await runInstallerAsync(
        ['--install-dir', installDir, '--bin-dir', binDir],
        baseEnv,
      );
      assert.equal(res.status, 0, `stdout:\n${res.stdout}\nstderr:\n${res.stderr}`);
      assert.match(res.stdout, /Verified SHA-256/);
      assert.match(res.stdout, /Kageha is installed!/);

      const wrapper = path.join(binDir, 'kageha');
      assert.match(execFileSync(wrapper, ['--help'], { encoding: 'utf8' }), /Usage: kageha \[COMMAND\]/);
      assert.equal(execFileSync(wrapper, ['doctor'], { encoding: 'utf8' }).trim(), 'doctor-ok v0.2.0');
      assert.equal(execFileSync(wrapper, ['token'], { encoding: 'utf8' }).trim(), 'mock-token-v0.2.0');
      assert.equal(execFileSync(wrapper, ['up', '--help'], { encoding: 'utf8' }).trim(), 'mock-kageha up --help (v0.2.0)');
      assert.match(execFileSync(wrapper, ['version'], { encoding: 'utf8' }), /tag=v0\.2\.0/);
      assert.equal(execFileSync(wrapper, ['path'], { encoding: 'utf8' }).trim(), path.join(installDir, 'current'));

      // 2. Upgrade to v0.2.1 via --version
      res = await runInstallerAsync(
        ['--version', 'v0.2.1', '--install-dir', installDir, '--bin-dir', binDir],
        baseEnv,
      );
      assert.equal(res.status, 0, res.stderr);
      assert.equal(execFileSync(wrapper, ['doctor'], { encoding: 'utf8' }).trim(), 'doctor-ok v0.2.1');

      // 3. Uninstall removes binaries but preserves ~/.kageha-local
      res = await runInstallerAsync(
        ['--uninstall', '--install-dir', installDir, '--bin-dir', binDir],
        baseEnv,
      );
      assert.equal(res.status, 0, res.stderr);
      assert.equal(fs.existsSync(wrapper), false);
      assert.equal(fs.existsSync(installDir), false);
      assert.equal(fs.readFileSync(path.join(dataDir, 'keep.txt'), 'utf8'), 'user-data');
    } finally {
      server.closeAllConnections?.();
      server.close();
    }
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('local --archive rejects bad SHA-256 and unsafe tar paths', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'kageha-inst-sec-'));
  try {
    const installDir = path.join(tmp, 'install');
    const binDir = path.join(tmp, 'bin');
    const bundle = createFakeBundleArchive(tmp, 'linux-x64', 'v0.2.0');

    // 1. Tampered checksum must fail
    const badSha = path.join(tmp, 'bad.sha256');
    fs.writeFileSync(badSha, `${'0'.repeat(64)}  kageha-linux-x64.tar.gz\n`);
    let res = runInstaller(
      ['--archive', bundle.archivePath, '--sha256', badSha, '--install-dir', installDir, '--bin-dir', binDir],
      { KAGEHA_TEST_OS: 'Linux', KAGEHA_TEST_ARCH: 'x86_64', KAGEHA_TEST_GLIBC: '2.39' },
    );
    assert.notEqual(res.status, 0);
    assert.match(res.stderr, /SHA-256 mismatch/);
    assert.equal(fs.existsSync(installDir), false);

    // 2. Valid local --archive succeeds
    res = runInstaller(
      ['--archive', bundle.archivePath, '--install-dir', installDir, '--bin-dir', binDir],
      { KAGEHA_TEST_OS: 'Linux', KAGEHA_TEST_ARCH: 'x86_64', KAGEHA_TEST_GLIBC: '2.39' },
    );
    assert.equal(res.status, 0, res.stderr);
    assert.equal(
      execFileSync(path.join(binDir, 'kageha'), ['doctor'], { encoding: 'utf8' }).trim(),
      'doctor-ok v0.2.0',
    );

    // 3. Archive with unexpected top-level path must fail before extraction
    const badStage = path.join(tmp, 'bad-stage');
    fs.mkdirSync(path.join(badStage, 'unexpected'), { recursive: true });
    fs.writeFileSync(path.join(badStage, 'unexpected', 'file.txt'), 'oops');
    const badArchive = path.join(tmp, 'kageha-linux-x64.tar.gz');
    execFileSync('tar', ['-czf', badArchive, '-C', badStage, 'unexpected']);
    const badArchiveSha = `${badArchive}.sha256`;
    fs.writeFileSync(badArchiveSha, `${sha256File(badArchive)}  kageha-linux-x64.tar.gz\n`);

    res = runInstaller(
      ['--archive', badArchive, '--install-dir', path.join(tmp, 'install2'), '--bin-dir', binDir],
      { KAGEHA_TEST_OS: 'Linux', KAGEHA_TEST_ARCH: 'x86_64', KAGEHA_TEST_GLIBC: '2.39' },
    );
    assert.notEqual(res.status, 0);
    assert.match(res.stderr, /unexpected entry/);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('optional --llm-* flags configure OpenAI-compatible and built-in providers via Kageha API', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'kageha-inst-llm-'));
  try {
    const installDir = path.join(tmp, 'install');
    const binDir = path.join(tmp, 'bin');
    const currentDir = path.join(installDir, 'current');
    fs.mkdirSync(path.join(currentDir, 'bin'), { recursive: true });

    const requests = [];
    const mockHost = http.createServer(async (req, res) => {
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const body = Buffer.concat(chunks).toString('utf8');
      requests.push({ method: req.method, url: req.url, headers: req.headers, body });

      if (req.url === '/login' && req.method === 'POST') {
        assert.equal(body, 'token=mock-setup-token');
        res.writeHead(303, { 'Set-Cookie': 'kageha_session=mock-cookie; Path=/; HttpOnly' });
        res.end();
        return;
      }
      assert.match(req.headers.cookie || '', /kageha_session=mock-cookie/);
      const parsed = body ? JSON.parse(body) : {};

      if (req.url === '/api/provider-setup/discover') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, models: [{ id: 'discovered-model-1' }, { id: 'discovered-model-2' }] }));
        return;
      }
      if (req.url === '/api/provider-setup/connect') {
        const model = parsed.models[0];
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({
          ok: true,
          provider: parsed.provider_name,
          id: `${parsed.provider_name}/${model}`,
          models: [`${parsed.provider_name}/${model}`],
        }));
        return;
      }
      if (req.url === '/api/provider-setup/roles') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, roles: parsed }));
        return;
      }
      if (req.url === '/api/provider-setup/test') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, model_id: parsed.model_id }));
        return;
      }
      if (req.url === '/api/provider-setup/key') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, provider: parsed.provider, ready: true }));
        return;
      }
      res.writeHead(404, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: 'Not found' }));
    });
    mockHost.listen(0, '127.0.0.1');
    await once(mockHost, 'listening');
    const addr = `127.0.0.1:${mockHost.address().port}`;

    // Create a mock `start` launcher that writes the mock host address to KAGEHA_LOCAL_READY_FILE.
    fs.writeFileSync(
      path.join(currentDir, 'start'),
      `#!/bin/sh
set -eu
case "\${1:-start}" in
  token) printf 'mock-setup-token\\n' ;;
  start)
    if [ -n "\${KAGEHA_LOCAL_READY_FILE:-}" ]; then
      printf '%s\\n' '${addr}' > "$KAGEHA_LOCAL_READY_FILE"
    fi
    trap 'exit 0' INT TERM HUP
    while :; do sleep 1; done
    ;;
esac
`,
      { mode: 0o755 },
    );

    try {
      const baseEnv = {
        KAGEHA_TEST_OS: 'Linux',
        KAGEHA_TEST_ARCH: 'x86_64',
        KAGEHA_TEST_GLIBC: '2.39',
      };

      // 1. OpenAI-compatible endpoint with auto-discovery + special chars in API key + live test
      let res = await runInstallerAsync(
        [
          '--llm-only',
          '--install-dir', installDir,
          '--bin-dir', binDir,
          '--llm-provider', 'my-gateway',
          '--llm-base-url', 'https://gateway.example/v1',
          '--llm-test',
        ],
        { ...baseEnv, KAGEHA_LLM_API_KEY: 'sk-test-"quoted"\\slash' },
      );
      assert.equal(res.status, 0, `stdout:\n${res.stdout}\nstderr:\n${res.stderr}`);
      assert.match(res.stdout, /Discovered model: discovered-model-1/);
      assert.match(res.stdout, /Connected model my-gateway\/discovered-model-1/);
      assert.match(res.stdout, /Live model test succeeded/);
      // API key must never be echoed to stdout or stderr
      assert.doesNotMatch(res.stdout + res.stderr, /sk-test-/);

      const connectReq = requests.find(r => r.url === '/api/provider-setup/connect');
      assert.ok(connectReq);
      const connectBody = JSON.parse(connectReq.body);
      assert.equal(connectBody.provider_name, 'my-gateway');
      assert.equal(connectBody.protocol, 'openai_compat');
      assert.equal(connectBody.base_url, 'https://gateway.example/v1');
      assert.equal(connectBody.api_key, 'sk-test-"quoted"\\slash');
      assert.deepEqual(connectBody.models, ['discovered-model-1']);

      const rolesReq = requests.find(r => r.url === '/api/provider-setup/roles');
      assert.deepEqual(JSON.parse(rolesReq.body), { default: 'my-gateway/discovered-model-1' });

      // 2. Built-in provider API key (OpenAI)
      requests.length = 0;
      res = await runInstallerAsync(
        [
          '--llm-only',
          '--install-dir', installDir,
          '--bin-dir', binDir,
          '--llm-provider', 'openai',
        ],
        { ...baseEnv, KAGEHA_LLM_API_KEY: 'sk-openai-fixture' },
      );
      assert.equal(res.status, 0, res.stderr);
      assert.match(res.stdout, /Saved openai API key/);
      assert.doesNotMatch(res.stdout + res.stderr, /sk-openai-fixture/);
      const keyReq = requests.find(r => r.url === '/api/provider-setup/key');
      assert.deepEqual(JSON.parse(keyReq.body), { provider: 'openai', api_key: 'sk-openai-fixture', verify: false });
    } finally {
      mockHost.closeAllConnections?.();
      mockHost.close();
    }
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});
