#!/usr/bin/env node
// Regenerate assets/locales/*.json from upstream Token Monitor's
// src/electron/renderer/i18n.js (a UMD/browser IIFE).
//
// Usage: node scripts/extract-locales.mjs <path-to-upstream-repo-or-i18n.js>
// Defaults to $TOKEN_MONITOR_UPSTREAM or ../token-monitor.
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const outDir = path.join(here, '..', 'assets', 'locales');

let src = process.argv[2] || process.env.TOKEN_MONITOR_UPSTREAM || path.join(here, '..', '..', 'token-monitor');
if (fs.statSync(src).isDirectory()) src = path.join(src, 'src', 'electron', 'renderer', 'i18n.js');
const code = fs.readFileSync(src, 'utf8');

// Evaluate in a sandbox with CommonJS `module` (the IIFE exports through it)
// and no `window`/`document`, so nothing touches the DOM.
const sandbox = { module: { exports: {} } };
sandbox.exports = sandbox.module.exports;
vm.runInNewContext(code, sandbox, { filename: src });
const api = sandbox.module.exports;
if (!api || !api.MESSAGES || !api.LANGUAGE_OPTIONS) throw new Error(`${src}: unexpected i18n.js shape`);

// Keys that exist only in the rewrite (no upstream message); their current
// translations are carried over from the existing files.
const RS_ONLY_KEYS = ['settings.appUpdate.noSource', 'dashboard.tab.ipCheck'];
const RS_ONLY_PREFIXES = ['ipCheck.', 'scanner.'];
// Our own keys inside upstream's groups: `settings.limits.rsCliFallbackGroup`.
const rsOnly = (key) =>
  RS_ONLY_KEYS.includes(key) || RS_ONLY_PREFIXES.some((prefix) => key.startsWith(prefix)) || /\.rs[A-Z]/.test(key);

fs.mkdirSync(outDir, { recursive: true });
const codes = api.LANGUAGE_OPTIONS.map((o) => o.value).filter((v) => v !== 'auto');
for (const code of codes) {
  const upstream = api.MESSAGES[code];
  if (!upstream) throw new Error(`no dictionary for ${code}`);
  const file = path.join(outDir, `${code}.json`);
  const previous = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : {};
  const messages = { ...upstream };
  for (const key of Object.keys(previous)) if (rsOnly(key) && !(key in messages)) messages[key] = previous[key];
  // Sort keys so regenerations diff cleanly.
  const sorted = Object.fromEntries(Object.keys(messages).sort().map((k) => [k, String(messages[k])]));
  fs.writeFileSync(file, JSON.stringify(sorted, null, 2) + '\n');
  console.log(`${code}: ${Object.keys(sorted).length} keys`);
}
