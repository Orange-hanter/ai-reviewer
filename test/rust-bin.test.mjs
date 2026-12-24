/**
 * Поиск Rust-бинарей (lib/rust-bin.mjs, RFC 20): потребитель получает бинари архивом релиза
 * в rust/bin, разработчик — сборкой в rust/target. Порядок решает, какой из них победит.
 */
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, writeFileSync, readFileSync, readdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defaultRustBin, execRustBin, rustBinDirs } from '../lib/rust-bin.mjs';

const ROOT = fileURLToPath(new URL('..', import.meta.url));

test('rust-bin: порядок каталогов — override, debug, release, архив релиза', () => {
  const dirs = rustBinDirs({ AI_REVIEWER_RUST_BIN_DIR: '/opt/bins' });
  assert.equal(dirs[0], '/opt/bins');
  assert.deepEqual(dirs.slice(1).map((d) => d.slice(ROOT.length)), ['rust/target/debug', 'rust/target/release', 'rust/bin']);
  assert.equal(rustBinDirs({}).length, 3, 'пустой override не добавляет каталог');
});

test('rust-bin: override-каталог побеждает, отсутствие бинаря даёт путь в target/debug', () => {
  const dir = mkdtempSync(join(tmpdir(), 'rust-bin-'));
  writeFileSync(join(dir, 'router-test-only'), '');
  assert.equal(defaultRustBin('router-test-only', { AI_REVIEWER_RUST_BIN_DIR: dir }), join(dir, 'router-test-only'));
  assert.equal(defaultRustBin('no-such-bin', { AI_REVIEWER_RUST_BIN_DIR: dir }), join(ROOT, 'rust/target/debug/no-such-bin'));
});

test('rust-bin: ни одна обёртка не держит путь к бинарю мимо defaultRustBin', () => {
  // Обёртка с захардкоженным rust/target/debug не увидит архив релиза: у потребителя она
  // молча уйдёт на deprecated JS-копию, и ни один тест машины с cargo этого не заметит.
  for (const f of readdirSync(join(ROOT, 'lib')).filter((n) => n.endsWith('.mjs') && n !== 'rust-bin.mjs')) {
    const code = readFileSync(join(ROOT, 'lib', f), 'utf8').split('\n')
      .filter((l) => !/^\s*(\*|\/\/)/.test(l)).join('\n');
    assert.ok(!/rust\/target\/(debug|release)\//.test(code), `lib/${f} ищет бинарь мимо defaultRustBin`);
  }
});

/** Бинарь-заглушка: sh-скрипт, считающий свои запуски в файле. */
function stubBin(body) {
  const dir = mkdtempSync(join(tmpdir(), 'rust-stub-'));
  const bin = join(dir, 'stub');
  const calls = join(dir, 'calls');
  writeFileSync(bin, `#!/bin/sh\necho x >> '${calls}'\n${body.replaceAll('$CALLS', calls)}\n`, { mode: 0o755 });
  return { bin, count: () => readFileSync(calls, 'utf8').trim().split('\n').length };
}

test('execRustBin: зависший бинарь — повтор, затем понятная ошибка, а не вечное ожидание', () => {
  const { bin, count } = stubBin('exec sleep 60');
  const t0 = Date.now();
  assert.throws(() => execRustBin(bin, '{}', { timeoutMs: 1000 }), (e) => {
    assert.equal(e.rustTimeout, true);
    assert.match(e.message, /stub не ответил за 1000 мс \(попыток: 2\)/);
    return true;
  });
  assert.equal(count(), 2);
  assert.ok(Date.now() - t0 < 30_000, 'вызов ограничен таймаутом');
});

test('execRustBin: разовое зависание лечится повтором', () => {
  const { bin } = stubBin('[ "$(wc -l < \'$CALLS\')" -eq 1 ] && exec sleep 60\ncat');
  assert.equal(execRustBin(bin, '{"a":1}', { timeoutMs: 2000 }), '{"a":1}');
});

test('execRustBin: exit ≠ 0 не повторяется, stderr доходит до обёртки', () => {
  const { bin, count } = stubBin('echo \'{"error":"boom"}\' >&2; exit 2');
  assert.throws(() => execRustBin(bin, '{}'), (e) => e.status === 2 && /boom/.test(e.stderr) && !e.rustTimeout);
  assert.equal(count(), 1);
});

test('rust-bin: таймаут обёртки не уходит молча на JS-копию (actionability, sensitiveSource)', async () => {
  const { bin } = stubBin('exec sleep 60');
  const saved = { ...process.env };
  process.env.AI_REVIEWER_ACTIONABILITY_BIN = bin;
  process.env.AI_REVIEWER_RUST_TIMEOUT_MS = '300';
  delete process.env.AI_REVIEWER_ACTIONABILITY_FORCE_JS;
  try {
    const { runActionabilityRust } = await import('../lib/actionability.mjs');
    assert.throws(() => runActionabilityRust('scoreActionability', { ctx: { sensitiveSource: 'x' } }), (e) => e.rustTimeout === true);
  } finally {
    process.env = saved;
  }
});

test('rust-bin: синхронный вызов бинаря — только через execRustBin', () => {
  // Прямой execFileSync(bin, …) в обёртке — вызов без таймаута: REL-001 вернётся.
  for (const f of readdirSync(join(ROOT, 'lib')).filter((n) => n.endsWith('.mjs') && n !== 'rust-bin.mjs')) {
    assert.ok(!/(execFileSync|spawnSync)\(bin\b/.test(readFileSync(join(ROOT, 'lib', f), 'utf8')), `lib/${f}`);
  }
});

test('resolveProfile: таймаут бинаря не подменяет профиль проекта дефолтным', async () => {
  const { resolveProfile } = await import('../lib/profile.mjs');
  const { bin } = stubBin('exec sleep 60');
  const dir = mkdtempSync(join(tmpdir(), 'profile-hung-'));
  writeFileSync(join(dir, '.ai-reviewer.json'), '{"name":"consumer"}');
  const saved = { ...process.env };
  process.env.AI_REVIEWER_CONFIG_BIN = bin;
  process.env.AI_REVIEWER_RUST_TIMEOUT_MS = '300';
  delete process.env.AI_REVIEWER_CONFIG_FORCE_JS;
  try {
    const timedOut = (e) => e.rustTimeout === true;
    assert.throws(() => resolveProfile({}, { cwd: dir }), timedOut, 'автопоиск');
    assert.throws(() => resolveProfile({ REVIEW_PROFILE: '.ai-reviewer.json' }, { cwd: dir }), timedOut, 'REVIEW_PROFILE');
  } finally {
    process.env = saved;
  }
});
