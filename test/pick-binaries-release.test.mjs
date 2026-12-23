/** Выбор релиза для CI-джоба consumer-binaries: окно сборки ассетов — не поломка, их отсутствие — поломка. */
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pickBinariesRelease, RUN_START_GRACE_MS } from './helpers/pick-binaries-release.mjs';

const TARGET = 'linux-x64';
const NAME = `ai-reviewer-bins-${TARGET}.tar.gz`;
const PUBLISHED = '2026-12-11T14:19:25Z';
const JUST_AFTER = Date.parse(PUBLISHED) + 5_000;
const LONG_AFTER = Date.parse(PUBLISHED) + RUN_START_GRACE_MS + 1;

const full = [{ name: NAME, state: 'uploaded' }, { name: `${NAME}.sha256`, state: 'uploaded' }];
const release = (tag_name, assets, extra = {}) =>
  ({ tag_name, assets, draft: false, prerelease: false, published_at: PUBLISHED, ...extra });
const run = (status, conclusion = null) => ({ head_branch: 'v2.0.0', status, conclusion });
const pick = (assets, runs, { now = JUST_AFTER, older = [release('v1.0.0', full)] } = {}) =>
  pickBinariesRelease({ latest: 'v2.0.0', releases: [release('v2.0.0', assets), ...older], runs, target: TARGET, now });

test('архив последнего релиза на месте → берётся он', () => {
  assert.deepEqual(pick(full, []), { tag: 'v2.0.0', building: null });
});

test('ассеты собираются → предыдущий релиз с архивом', () => {
  const fallback = { tag: 'v1.0.0', building: 'v2.0.0' };
  assert.deepEqual(pick([], [run('in_progress')]), fallback);
  assert.deepEqual(pick([], [run('queued')], { now: LONG_AFTER }), fallback, 'очередь раннеров дольше grace');
  assert.deepEqual(pick([], []), fallback, 'прогон ещё не появился: секунды после публикации');
  assert.deepEqual(pick([], [run('in_progress'), run('completed', 'failure')]), fallback, 'перезапуск после сбоя');
});

test('загрузка на середине: архив без .sha256 или в состоянии starter не годится', () => {
  assert.equal(pick([full[0]], [run('in_progress')]).tag, 'v1.0.0');
  assert.equal(pick([{ ...full[0], state: 'starter' }, full[1]], [run('in_progress')]).tag, 'v1.0.0');
});

test('сборка завершилась без ассетов → ошибка, а не тихий откат на старый релиз', () => {
  for (const conclusion of ['success', 'failure', 'cancelled']) {
    assert.throws(() => pick([], [run('completed', conclusion)]), new RegExp(`v2\\.0\\.0.*${conclusion}`));
  }
});

test('release-binaries так и не запустился → ошибка после grace', () => {
  assert.throws(() => pick([], [], { now: LONG_AFTER }), /не запускался/);
  // Прогон чужого тега не считается своим.
  assert.throws(() => pick([], [{ ...run('in_progress'), head_branch: 'v1.0.0' }], { now: LONG_AFTER }), /не запускался/);
});

test('откат пропускает черновики, pre-release и релизы без архива; не на что откатиться → ошибка', () => {
  const older = [
    release('v1.3.0', full, { draft: true }), release('v1.2.0-rc.1', full, { prerelease: true }),
    release('v1.1.0', []), release('v1.0.0', full),
  ];
  assert.equal(pick([], [run('in_progress')], { older }).tag, 'v1.0.0');
  assert.throws(() => pick([], [run('in_progress')], { older: older.slice(0, 3) }), /другого релиза/);
});

test('ci.yml берёт тег через этот выбор и может читать прогоны', () => {
  const ci = readFileSync(new URL('../.github/workflows/ci.yml', import.meta.url), 'utf8');
  const job = ci.slice(ci.indexOf('\n  consumer-binaries:'));
  assert.match(job, /REF="\$\(node test\/helpers\/pick-binaries-release\.mjs linux-x64\)"/);
  assert.match(job, /actions: read/);
});
