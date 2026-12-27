// История находки между прогонами (RFC 13): номер прогона и возраст через весь run() — от футера
// прошлого sticky до футера нового.
import './helpers/reference-profile.mjs';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createGithubClient } from '../lib/github.mjs';
import { defaultRustBin } from '../lib/rust-bin.mjs';

const { createReviewPipeline, extractStickyFooterRaw, loadReviewConfig, nextRunIndex, MARKERS } =
  await import('../index.mjs');

/** Возраст считает только Rust — без бинаря поля в футере нет. */
const NO_BIN = existsSync(defaultRustBin('history')) ? false : 'нет бинаря history — сначала cargo build';

const LINES = ['const a = 1;', 'const b = 3;', 'export function foo() { return a; }'];
const diffOf = (lines) => `diff --git a/foo.ts b/foo.ts
--- a/foo.ts
+++ b/foo.ts
@@ -0,0 +1,${lines.length} @@
${lines.map((l) => `+${l}`).join('\n')}
`;

/** Клиент GitHub с лентой из одного sticky — чтение футера настоящее, без сети. */
function readSticky(body) {
  const cfg = { github: { repo: 'o/r', prNumber: '1', token: 't', api: 'https://api.github.test', trustedAuthors: ['bot'] } };
  const comments = body ? [{ id: 1, body, user: { login: 'bot', type: 'Bot' } }] : [];
  const fetch = async () => new Response(JSON.stringify(comments), { status: 200, headers: { 'content-type': 'application/json' } });
  return createGithubClient(cfg, () => {}, { fetch }).readPriorStickyData();
}

const footerOf = (md) => JSON.parse(extractStickyFooterRaw(md));
const sticky = (data) => `${MARKERS.review}\n<!-- ${MARKERS.dataKey}${JSON.stringify(data)} -->`;
const finding = (line, extra = {}) => ({
  file: 'foo.ts', line, severity: 'minor', title: `находка ${line}`, body: 'текст', confidence: 0.9, model: 'm1', ...extra,
});

/** Один прогон; возвращает sticky, который прочитает следующий. */
async function run({ sha, prior = '', lines = LINES, findings }) {
  const patch = join(tmpdir(), `pr-review-history-${process.pid}-${Math.random().toString(36).slice(2)}.patch`);
  await writeFile(patch, diffOf(lines));
  let md = '';
  try {
    const cfg = loadReviewConfig({
      OLLAMA_API_KEY: 'k', GITHUB_TOKEN: 't', REVIEW_MODE: 'consensus', OLLAMA_MODELS: 'm1,m2',
      REVIEW_OBSERVABILITY: '0', REVIEW_EXPORT: '0', REVIEW_AUTO_TRIAGE: '0', REVIEW_VERIFIER: '0',
    }, { dryRun: false, diffFile: patch, headSha: sha, repo: 'o/r', prNumber: 1 });
    await createReviewPipeline(cfg, {
      log: () => {},
      die: (m) => { throw new Error(`die: ${m}`); },
      repoFiles: async () => null,
      graphify: { buildBlastRadius: async () => [] },
      prescan: {
        run: async () => ({
          findings: [], scanned: 0, skipped: 0, truncated: false, lintableTotal: 0, byTool: null, error: null, promptSection: '',
        }),
      },
      engine: {
        reviewAllModels: async () => [{ model: 'm1', summary: 's', verdict: 'comment', findings }],
        verifyFindings: async () => [],
      },
      github: {
        readPriorStickyData: () => readSticky(prior),
        deleteStaleInline: async () => 0,
        postReview: async () => 1,
        upsertSticky: async (body) => { md = body; return 'created'; },
      },
    }).run();
  } finally {
    await rm(patch, { force: true });
  }
  return md;
}

const shaOf = (n) => String(n).repeat(40);

test('runIndex растёт через шесть прогонов и не упирается в окно runs', async () => {
  let md = '';
  const seen = [];
  for (let n = 1; n <= 6; n++) {
    md = await run({ sha: shaOf(n), prior: md, findings: [finding(2)] });
    seen.push(footerOf(md).runIndex);
  }
  assert.deepEqual(seen, [1, 2, 3, 4, 5, 6]);
  assert.equal(footerOf(md).runs.length, 5);
});

test('возраст растёт на том же коде, хотя строка сдвинулась, и держит sha первой встречи', { skip: NO_BIN }, async () => {
  const first = await run({ sha: shaOf(1), findings: [finding(2)] });
  assert.equal(footerOf(first).findings[0].seen, undefined, 'одна встреча в футер не пишется');
  const second = await run({ sha: shaOf(2), prior: first, findings: [finding(2)] });
  const third = await run({
    sha: shaOf(3), prior: second, lines: ['// шапка', ...LINES], findings: [finding(3, { title: 'другими словами' })],
  });
  const [f] = footerOf(third).findings;
  assert.deepEqual([f.line, f.seen, f.firstSeenSha], [3, 3, '1111111']);
});

test('код под находкой изменился — возраст начинается заново', { skip: NO_BIN }, async () => {
  const first = await run({ sha: shaOf(1), findings: [finding(2)] });
  const second = await run({ sha: shaOf(2), prior: first, findings: [finding(2)] });
  assert.equal(footerOf(second).findings[0].seen, 2);
  const edited = [LINES[0], 'const b = 4;', LINES[2]];
  const third = await run({ sha: shaOf(3), prior: second, lines: edited, findings: [finding(2)] });
  assert.equal(footerOf(third).findings[0].seen, undefined);
  const fourth = await run({ sha: shaOf(4), prior: third, lines: edited, findings: [finding(2)] });
  const [f] = footerOf(fourth).findings;
  assert.deepEqual([f.seen, f.firstSeenSha], [2, '3333333']);
});

test('футер старого формата: номер — по окну runs, находка считается виденной один раз', { skip: NO_BIN }, async () => {
  const { fp } = footerOf(await run({ sha: shaOf(1), findings: [finding(2)] })).findings[0];
  const old = sticky({
    sha: 'aaaaaaa', findings: [{ file: 'foo.ts', line: 2, severity: 'minor', title: 'находка 2', fp }],
    runs: [{ sha: '9999999' }, { sha: 'aaaaaaa' }],
  });
  const footer = footerOf(await run({ sha: shaOf(2), prior: old, findings: [finding(2)] }));
  assert.equal(footer.runIndex, 3);
  assert.deepEqual([footer.findings[0].seen, footer.findings[0].firstSeenSha], [2, 'aaaaaaa']);
});

test('возраст не теряется у находки за сороковой', { skip: NO_BIN }, async () => {
  const lines = Array.from({ length: 60 }, (_, i) => `const v${i} = ${i};`);
  const findings = () => lines.map((_, i) => finding(i + 1));
  const first = await run({ sha: shaOf(1), lines, findings: findings() });
  const footer = footerOf(await run({ sha: shaOf(2), prior: first, lines, findings: findings() }));
  assert.equal(footer.findings.length, 60);
  assert.deepEqual(footer.findings.filter((f) => f.seen !== 2).map((f) => f.line), []);
});

test('nextRunIndex: без прошлого прогона — первый; битый runIndex в футере не принимается', async () => {
  assert.equal(nextRunIndex(undefined), 1);
  assert.equal(nextRunIndex({ findings: [], runs: [], sha: '' }), 1);
  for (const runIndex of ['7', -1, 1.5, null]) {
    const prior = await readSticky(sticky({ sha: 'a', findings: [], runs: [{ sha: 'a' }], runIndex }));
    assert.equal(nextRunIndex(prior), 2);
  }
});
