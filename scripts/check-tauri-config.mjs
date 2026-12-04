import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync, readdirSync } from 'node:fs';

const root = new URL('../', import.meta.url);
const tauri = new URL('src-tauri/', root);
const readJson = (file, directory) => JSON.parse(readFileSync(new URL(file, directory), 'utf8'));
const isObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const isEmptyList = (value) => Array.isArray(value) && value.length === 0;

// Tauri uses JSON Merge Patch: objects merge, arrays replace, and null removes a key.
function mergePatch(base, patch) {
  if (!isObject(patch)) return patch;
  const result = isObject(base) ? { __proto__: null, ...base } : Object.create(null);
  for (const [key, value] of Object.entries(patch)) {
    if (value === null) delete result[key];
    else result[key] = mergePatch(result[key], value);
  }
  return result;
}

const assets = ["'self'", 'asset:', 'http://asset.localhost', 'https://asset.localhost'];
const required = {
  'default-src': ["'self'"],
  'script-src': ["'self'"],
  'style-src': ["'self'", "'unsafe-inline'"],
  'font-src': ["'self'"],
  'img-src': assets,
  'media-src': assets,
  'connect-src': ["'self'", 'ipc:', 'http://ipc.localhost'],
  'object-src': ["'none'"],
  'base-uri': ["'self'"],
  'frame-ancestors': ["'none'"],
};
const optional = {
  'img-src': ['data:', 'blob:'],
  'media-src': ['blob:'],
  'connect-src': ['ws://localhost:1420'],
};

function checkCsp(csp, label) {
  assert(typeof csp === 'string' || isObject(csp), `${label} must be an explicit CSP`);
  const directives = typeof csp === 'string'
    ? csp.split(';').map((entry) => entry.trim()).filter(Boolean).map((entry) => {
        const [name, ...sources] = entry.split(/\s+/);
        return [name, sources];
      })
    : Object.entries(csp);
  const seen = new Set();
  for (const [name, value] of directives) {
    assert(Object.hasOwn(required, name), `${label}: unreviewed directive ${name}`);
    assert(!seen.has(name), `${label}: duplicate directive ${name}`);
    seen.add(name);
    const sources = typeof value === 'string' ? value.trim().split(/\s+/) : value;
    assert(Array.isArray(sources), `${label}: ${name} must have a source list`);
    for (const source of sources) {
      assert(required[name].includes(source) || optional[name]?.includes(source),
        `${label}: ${name} does not allow source ${JSON.stringify(source)}`);
    }
    for (const source of required[name]) {
      assert(sources.includes(source), `${label}: ${name} is missing ${source}`);
    }
  }
  for (const name of Object.keys(required)) {
    assert(seen.has(name), `${label}: missing directive ${name}`);
  }
}

function checkSecurity(config, file) {
  const security = config?.app?.security ?? {};
  // Keep the gate aligned with the schema's canonical keys instead of letting
  // Tauri's kebab-case aliases introduce a second, unchecked setting.
  for (const alias of ['asset-protocol', 'dev-csp', 'dangerous-disable-asset-csp-modification']) {
    assert(!Object.hasOwn(security, alias), `${file}: use the schema's canonical key instead of ${alias}`);
  }
  checkCsp(security.csp, `${file} CSP`);
  if (security.devCsp != null) checkCsp(security.devCsp, `${file} dev CSP`);
  const disabled = security.dangerousDisableAssetCspModification ?? false;
  assert(disabled === false || isEmptyList(disabled), `${file}: keep Tauri's CSP nonce and hash injection enabled`);
  const assetProtocol = security.assetProtocol;
  assert(assetProtocol?.enable === true, `${file}: asset protocol must be enabled for local previews`);
  const { scope } = assetProtocol;
  assert(scope === undefined || isEmptyList(scope) ||
    (isObject(scope) && isEmptyList(scope.allow ?? []) && isEmptyList(scope.deny ?? [])),
  `${file}: static asset scope must be empty; grant access at runtime`);
}

function checkResource(bundle, source, label) {
  assert(['', '.', './'].includes(bundle?.resources?.[source]),
    `${label}: bundle ${source} at the root of the resource directory`);
}

const mode = process.argv[2];
const base = readJson('tauri.conf.json', tauri);
const overlays = new Map();
for (const file of readdirSync(tauri)) {
  assert(!/^tauri(?:\.(?:android|ios|linux|macos|windows))?(?:\.conf\.json5|\.toml)$/i.test(file),
    `${file}: use JSON so that the app config gate can validate it`);
  const platform = /^tauri\.(android|ios|linux|macos|windows)\.conf\.json$/i.exec(file)?.[1].toLowerCase();
  if (platform) {
    assert(!overlays.has(platform), `${file}: duplicate ${platform} config overlay`);
    overlays.set(platform, { file, config: mergePatch(base, readJson(file, tauri)) });
  }
}
const windows = overlays.get('windows')?.config ?? base;

if (mode === '--staged-windows-bundle') {
  const libraries = readdirSync(new URL('libav/', tauri), { withFileTypes: true })
    .filter((entry) => entry.isFile() && entry.name.endsWith('.dll'));
  assert(libraries.length > 0, 'Stage the Windows libav DLLs before checking their bundle placement');
  for (const library of libraries) checkResource(windows.bundle, `libav/${library.name}`, 'Windows');
} else {
  assert(mode === undefined || mode === '--release', `Unknown check mode: ${mode}`);
  assert(typeof base.version === 'string' && base.version.length > 0, 'Tauri must declare an explicit version');
  if (mode === '--release') {
    const expectedTag = `v${base.version}`;
    assert.equal(process.argv[3], expectedTag, `Release tag must be ${expectedTag} for the checked-out Tauri version`);
  }
  checkSecurity(base, 'tauri.conf.json');
  for (const { file, config } of overlays.values()) {
    checkSecurity(config, file);
    assert.equal(config.version, base.version, `${file}: do not override the app version`);
  }
  for (const [platform, config] of [['Windows', windows], ['Linux', overlays.get('linux')?.config ?? base]]) {
    const bundle = config.bundle;
    assert.equal(bundle?.active, true, `${platform}: bundling must be enabled`);
    assert(Array.isArray(bundle.externalBin) && bundle.externalBin.includes('binaries/klipt-ffmpeg'),
      `${platform}: bundle the FFmpeg sidecar so no system FFmpeg is required`);
    checkResource(bundle, 'vendor/ffmpeg/LICENSE-libav.txt', platform);
  }
  const { targets } = windows.bundle;
  assert(targets === 'all' || (Array.isArray(targets) && targets.includes('msi') && targets.includes('nsis')),
    'Windows releases must build both MSI and NSIS installers');
  const app = readJson('package.json', root);
  assert.equal(app.version, base.version, 'package.json version must match tauri.conf.json');
  const npmLock = readJson('package-lock.json', root);
  assert.equal(npmLock.version, base.version, 'package-lock.json version must match tauri.conf.json');
  assert.equal(npmLock.packages?.['']?.version, base.version, 'npm root package lock must match tauri.conf.json');
  const metadata = JSON.parse(execFileSync('cargo', [
    'metadata', '--no-deps', '--offline', '--format-version', '1', '--manifest-path', 'src-tauri/Cargo.toml',
  ], { cwd: root, encoding: 'utf8' }));
  const crate = metadata.packages.find(({ name }) => name === 'klipt');
  assert.equal(crate?.version, base.version, 'Cargo package version must match tauri.conf.json');
}
