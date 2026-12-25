// GLD-002: недоступная модель — «кейс не измерен», а не вердикт «блок».
// Запуск: node --test test/gold-unmeasured.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { aggregateBenchmark, scoreFromRecord, unmeasuredReason } from '../lib/benchmark.mjs';

const ROOT = fileURLToPath(new URL('..', import.meta.url));

const patch = (file, line) => `diff --git a/${file} b/${file}\n--- a/${file}\n+++ b/${file}\n@@ -1,1 +1,2 @@\n a\n+${line}\n`;

function run(args, env) {
  return new Promise((ok, fail) => {
    const p = spawn(process.execPath, args, { cwd: ROOT, env: { ...process.env, ...env }, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '';
    p.stdout.on('data', (d) => { out += d; });
    p.stderr.on('data', (d) => { out += d; });
    p.on('error', fail);
    p.on('close', (code) => ok({ code, out }));
  });
}

test('gold: API отвечает отказом — кейс не измерен, код выхода ненулевой', { timeout: 120_000 }, async () => {
  const dir = await mkdtemp(join(tmpdir(), 'gold-unmeasured-'));
  const server = createServer((req, res) => {
    req.resume();
    res.writeHead(401, { 'content-type': 'application/json' });
    res.end('{"error":{"message":"no key"}}');
  });
  try {
    await new Promise((ok) => { server.listen(0, '127.0.0.1', ok); });
    // Разметка «ждём блок» раньше совпадала с fail-closed и засчитывалась пройденной.
    for (const [id, file, line, wouldBlock] of [
      ['tp-block', 'src/a.ts', 'export const x = eval(process.argv[2]);', true],
      ['clean-code', 'src/b.ts', 'export const y = 1;', false],
      ['clean-docs', 'docs/a.md', 'текст', false],
    ]) {
      await mkdir(join(dir, id));
      await writeFile(join(dir, id, 'meta.json'), JSON.stringify({ id, type: 'tp', expect: { wouldBlock } }));
      await writeFile(join(dir, id, 'diff.patch'), patch(file, line));
    }
    const jsonl = join(dir, 'out.jsonl');
    const { code, out } = await run(['bin/pr-review-gold.mjs', '--jsonl', jsonl], {
      REVIEW_GOLD_DIR: dir, LLM_API_KEY: 'test', LLM_BASE_URL: `http://127.0.0.1:${server.address().port}`,
      // Настройка пользователя не должна вернуть «не блокирует» вместо «не измерен».
      REVIEW_LLM_REQUIRED: '0',
    });
    assert.equal(code, 1, out);
    const recs = Object.fromEntries((await readFile(jsonl, 'utf8')).trim().split('\n').map((l) => [JSON.parse(l).id, JSON.parse(l)]));
    for (const id of ['tp-block', 'clean-code']) {
      assert.ok(recs[id].unmeasured, `${id}: ${out}`);
      assert.equal('wouldBlock' in recs[id] || 'code' in recs[id], false);
    }
    assert.equal(recs['clean-docs'].unmeasured, undefined, 'пропуск роутером — измеренный исход');
    assert.equal(recs['clean-docs'].wouldBlock, false);
    assert.match(out, /не измерено кейсов: 2 из 3/);

    const bench = await run(['bin/pr-review-benchmark.mjs', jsonl], {});
    assert.match(bench.out, /Cases: 1\/1 passed/);
    assert.match(bench.out, /не измерено \(модель недоступна\): 2/);
    assert.equal(bench.code, 1);
  } finally {
    server.close();
    server.closeAllConnections();
    await rm(dir, { recursive: true, force: true });
  }
});

test('unmeasured: вне долей, но в отдельном счётчике', () => {
  const meta = { id: 'a', type: 'tp', expect: { wouldBlock: true, mustFindTitles: ['x'], mustFindLocations: [{ file: 'a.ts', line: 1 }] } };
  const agg = aggregateBenchmark([
    scoreFromRecord({ id: 'a', meta, unmeasured: 'llm unavailable' }),
    scoreFromRecord({ id: 'b', meta: { id: 'b', expect: { wouldBlock: false } }, wouldBlock: false, findings: [] }),
  ]);
  assert.deepEqual([agg.total, agg.passed, agg.unmeasured], [1, 1, 1]);
  assert.deepEqual([agg.wouldBlock.expected, agg.recall.targets, agg.locationCaseRecall.cases], [1, 0, 0]);
});

test('unmeasuredReason: сбой — да, пропуск роутером и обычный блок — нет', () => {
  assert.equal(unmeasuredReason({ exitCode: 1, wouldBlock: true, degraded: true, reason: 'llm unavailable' }), 'llm unavailable');
  assert.equal(unmeasuredReason({ exitCode: 0, degraded: true, routed: true, reason: 'router skip' }), null);
  assert.equal(unmeasuredReason({ exitCode: 1, wouldBlock: true, degraded: false }), null);
});
