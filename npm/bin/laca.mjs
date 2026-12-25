#!/usr/bin/env node
import { spawn, spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import https from 'node:https';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PKG_VERSION = JSON.parse(
  fs.readFileSync(path.join(__dirname, '..', 'package.json'), 'utf8'),
).version;
const VERSION = process.env.LACA_VERSION || PKG_VERSION;
const REPO = process.env.LACA_REPO || 'RizkySugiharto/laca-mcp';

function platformTarget() {
  const p = process.platform;
  const a = process.arch;
  if (p === 'win32' && a === 'x64') return { target: 'x86_64-pc-windows-msvc', ext: 'zip', bin: 'laca.exe' };
  if (p === 'win32' && a === 'arm64') return { target: 'aarch64-pc-windows-msvc', ext: 'zip', bin: 'laca.exe' };
  if (p === 'darwin' && a === 'arm64') return { target: 'aarch64-apple-darwin', ext: 'tar.gz', bin: 'laca' };
  if (p === 'darwin' && a === 'x64') return { target: 'x86_64-apple-darwin', ext: 'tar.gz', bin: 'laca' };
  if (p === 'linux' && a === 'x64') return { target: 'x86_64-unknown-linux-gnu', ext: 'tar.gz', bin: 'laca' };
  if (p === 'linux' && a === 'arm64') return { target: 'aarch64-unknown-linux-gnu', ext: 'tar.gz', bin: 'laca' };
  throw new Error(`Unsupported platform: ${p}/${a}`);
}

function cacheDir() {
  if (process.platform === 'win32') {
    return path.join(process.env.LOCALAPPDATA || os.homedir(), 'laca', 'bin', VERSION);
  }
  return path.join(os.homedir(), '.cache', 'laca', 'bin', VERSION);
}

function downloadBuffer(url, redirects = 0) {
  if (redirects > 5) return Promise.reject(new Error(`Too many redirects fetching ${url}`));
  return new Promise((resolve, reject) => {
    https.get(url, { headers: { 'User-Agent': 'laca-mcp-launcher' } }, (res) => {
      if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
        res.resume();
        return resolve(downloadBuffer(res.headers.location, redirects + 1));
      }
      if (res.statusCode !== 200) {
        res.resume();
        return reject(new Error(`HTTP ${res.statusCode} downloading ${url}`));
      }
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve(Buffer.concat(chunks)));
      res.on('error', reject);
    }).on('error', reject);
  });
}

function downloadFile(url, dest, redirects = 0) {
  if (redirects > 5) return Promise.reject(new Error(`Too many redirects fetching ${url}`));
  return new Promise((resolve, reject) => {
    https.get(url, { headers: { 'User-Agent': 'laca-mcp-launcher' } }, (res) => {
      if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
        res.resume();
        return resolve(downloadFile(res.headers.location, dest, redirects + 1));
      }
      if (res.statusCode !== 200) {
        res.resume();
        return reject(new Error(`HTTP ${res.statusCode} downloading ${url}`));
      }
      const out = fs.createWriteStream(dest);
      res.pipe(out);
      out.on('finish', () => out.close(resolve));
      out.on('error', reject);
    }).on('error', reject);
  });
}

async function verifyChecksum(filePath, assetName, baseUrl) {
  if (process.env.LACA_SKIP_CHECKSUM === '1') {
    console.error('[laca] Warning: skipping SHA-256 verification (LACA_SKIP_CHECKSUM=1).');
    return;
  }
  const sumsUrl = `${baseUrl}/SHA256SUMS.txt`;
  const sumsText = (await downloadBuffer(sumsUrl)).toString('utf8');
  const line = sumsText
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find((l) => l.endsWith(` ${assetName}`) || l.endsWith(`*${assetName}`));

  if (!line) {
    throw new Error(`Checksum entry for ${assetName} not found in SHA256SUMS.txt`);
  }
  const expected = line.split(/\s+/)[0].toLowerCase();
  const actual = crypto.createHash('sha256').update(fs.readFileSync(filePath)).digest('hex');

  if (actual !== expected) {
    fs.rmSync(filePath, { force: true });
    throw new Error(`SHA-256 mismatch for ${assetName}: expected ${expected}, got ${actual}`);
  }
}

async function ensureBinary() {
  const { target, ext, bin } = platformTarget();
  const dir = cacheDir();
  const binPath = path.join(dir, bin);
  if (fs.existsSync(binPath)) return binPath;

  fs.mkdirSync(dir, { recursive: true });
  const asset = `laca-${target}.${ext}`;
  const archive = path.join(dir, asset);
  const baseUrl = `https://github.com/${REPO}/releases/download/v${VERSION}`;
  const url = `${baseUrl}/${asset}`;

  console.error(`[laca] Downloading prebuilt Rust binary (${asset}) — no Rust install required...`);
  await downloadFile(url, archive);
  await verifyChecksum(archive, asset, baseUrl);

  if (ext === 'zip') {
    const res = spawnSync('powershell.exe', [
      '-NoProfile', '-Command',
      `Expand-Archive -Path '${archive}' -DestinationPath '${dir}' -Force`
    ], { stdio: 'inherit' });
    if (res.status !== 0) throw new Error('Failed extracting zip archive');
  } else {
    const res = spawnSync('tar', ['-xzf', archive, '-C', dir], { stdio: 'inherit' });
    if (res.status !== 0) throw new Error('Failed extracting tar.gz archive');
    fs.chmodSync(binPath, 0o755);
  }
  fs.rmSync(archive, { force: true });
  return binPath;
}

const binPath = await ensureBinary();
const child = spawn(binPath, process.argv.slice(2), { stdio: 'inherit' });
child.on('exit', (code) => process.exit(code ?? 0));
