'use strict'
/**
 * Sync the package version across:
 *  - root package.json (source of truth)
 *  - root Cargo.toml [workspace.package] version
 *  - all optionalDependencies entries in root package.json
 *  - crates/kc-node/package.json (if it exists)
 *  - the VERSION constant exported from src/index.ts
 *
 * That last one was missing until 2.0.0, which is why 1.0.0 shipped telling
 * every consumer it was 0.7.0. `version_is_the_same_everywhere` in
 * crates/kc-core/src/lib.rs fails the build if they drift again.
 *
 * Run automatically by `npm version <bump>` via the "version" lifecycle script.
 * Can also be invoked manually after editing package.json.
 *
 * Usage:
 *   node scripts/sync-versions.js
 *   npm version patch    # automatically calls this
 */

const { readFileSync, writeFileSync, existsSync } = require('node:fs')
const { join } = require('node:path')

const ROOT = join(__dirname, '..')

// ─── Source of truth: root package.json ─────────────────────────────────────

const ROOT_PKG_PATH = join(ROOT, 'package.json')
const ROOT_PKG = JSON.parse(readFileSync(ROOT_PKG_PATH, 'utf8'))
const VERSION = ROOT_PKG.version

console.log(`syncing version → ${VERSION}`)

// ─── 1. Sync optionalDependencies in root package.json ──────────────────────

let optionalDepsUpdated = 0
if (ROOT_PKG.optionalDependencies) {
  for (const dep of Object.keys(ROOT_PKG.optionalDependencies)) {
    if (dep.startsWith('@kryxjs/core-')) {
      ROOT_PKG.optionalDependencies[dep] = VERSION
      optionalDepsUpdated += 1
    }
  }
  writeFileSync(ROOT_PKG_PATH, JSON.stringify(ROOT_PKG, null, 2) + '\n')
  console.log(`  ✓ root package.json — synced ${optionalDepsUpdated} optionalDependencies`)
}

// ─── 2. Sync Cargo.toml [workspace.package] version ─────────────────────────

const CARGO_TOML_PATH = join(ROOT, 'Cargo.toml')
if (existsSync(CARGO_TOML_PATH)) {
  let cargo = readFileSync(CARGO_TOML_PATH, 'utf8')
  const before = cargo
  // Match the FIRST `version = "X.Y.Z"` line (which is the workspace one)
  cargo = cargo.replace(/^version\s*=\s*"[^"]+"/m, `version = "${VERSION}"`)
  if (cargo !== before) {
    writeFileSync(CARGO_TOML_PATH, cargo)
    console.log(`  ✓ Cargo.toml — workspace.package.version → ${VERSION}`)
  } else {
    console.log(`  ⚠ Cargo.toml — no version field changed (already in sync?)`)
  }
} else {
  console.log(`  ⚠ Cargo.toml not found at ${CARGO_TOML_PATH}, skipping`)
}

// ─── 3. Sync crates/kc-node/package.json IF it exists ───────────────────────

const KCNODE_PKG_PATH = join(ROOT, 'crates', 'kc-node', 'package.json')
if (existsSync(KCNODE_PKG_PATH)) {
  const KCNODE_PKG = JSON.parse(readFileSync(KCNODE_PKG_PATH, 'utf8'))
  KCNODE_PKG.version = VERSION
  writeFileSync(KCNODE_PKG_PATH, JSON.stringify(KCNODE_PKG, null, 2) + '\n')
  console.log(`  ✓ crates/kc-node/package.json — version → ${VERSION}`)
} else {
  // Not an error — kc-node may not have its own package.json
}

// ─── 4. Sync the VERSION constant in src/index.ts ───────────────────────────

const INDEX_TS_PATH = join(ROOT, 'src', 'index.ts')
if (existsSync(INDEX_TS_PATH)) {
  const before = readFileSync(INDEX_TS_PATH, 'utf8')
  const after = before.replace(
    /^export const VERSION = '[^']*'$/m,
    `export const VERSION = '${VERSION}'`,
  )
  if (after !== before) {
    writeFileSync(INDEX_TS_PATH, after)
    console.log(`  ✓ src/index.ts — VERSION → ${VERSION}`)
  } else if (after.includes(`export const VERSION = '${VERSION}'`)) {
    console.log(`  ✓ src/index.ts — already ${VERSION}`)
  } else {
    // Louder than a warning: a silent miss here is the exact bug this step
    // was added for.
    console.error('  ✗ src/index.ts — no `export const VERSION` line found')
    process.exitCode = 1
  }
} else {
  console.error(`  ✗ src/index.ts not found at ${INDEX_TS_PATH}`)
  process.exitCode = 1
}

console.log('done.')
