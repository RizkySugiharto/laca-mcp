#!/usr/bin/env node
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import https from 'node:https';

const VERSION = process.env.LACA_VERSION || '0.1.0';
const REPO = process.env.LACA_REPO || 'local-agentic-coding-assistant-mcp';

function platformTarget() {
  const p = process.platform;
  const a = process.arch;
  if (p === 'win32' && a === 'x64') return { target: 'x86_64-pc-windows-msvc', ext: 'zip', bin: 'laca.exe' };
  if (p === 'win32' && a === 'arm64') return { target: 'aarch64-pc-windows-msvc', ext: 'zip', bin: 'laca.exe' };
  if (p === 'darwin' && a === 'arm64') return { target: 'aarch64-apple-darwin', ext: 'tar.gz', bin: 'laca' };
  if (p === 'darwin' && a === 'x64') return { target: 'x86_64-apple-darwin', ext: 'tar.gz', bin: 'laca' };
  if (p === 'linux' && a === 'x64') return { target: 'x86_64-unknown-linux-musl', ext: 'tar.gz', bin: 'laca' };
  if (p === 'linux' && a === 'arm64') return { target: 'aarch64-unknown-linux-musl', ext: 'tar.gz', bin: 'laca' };
  throw new Error(`Unsupported platform: ${p}/${a}`);
}

function cacheDir() {
  if (process.platform === 'win32') {
    return path.join(process.env.LOCALAPPDATA || os.homedir(), 'laca', 'bin', VERSION);
  }
  return path.join(os.homedir(), '.cache', 'laca', 'bin', VERSION);
}

function downloadFile(url, dest) {
  return new Promise((resolve, reject) => {
    https.get(url, { headers: { 'User-Agent': 'laca-mcp-launcher' } }, (res) => {
      if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
        return resolve(downloadFile(res.headers.location, dest));
      }
      if (res.statusCode !== 200) {
        return reject(new Error(`HTTP ${res.statusCode} downloading ${url}`));
      }
      const out = fs.createWriteStream(dest);
      res.pipe(out);
      out.on('finish', () => out.close(resolve));
      out.on('error', reject);
    }).on('error', reject);
  });
}

async function ensureBinary() {
  const { target, ext, bin } = platformTarget();
  const dir = cacheDir();
  const binPath = path.join(dir, bin);
  if (fs.existsSync(binPath)) return binPath;

  fs.mkdirSync(dir, { recursive: true });
  const asset = `laca-${target}.${ext}`;
  const archive = path.join(dir, asset);
  const url = `https://github.com/${REPO}/releases/download/v${VERSION}/${asset}`;

  console.error(`[laca] Downloading prebuilt Rust binary (${asset}) — no Rust install required...`);
  await downloadFile(url, archive);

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
