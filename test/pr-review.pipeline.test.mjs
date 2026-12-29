// DI-тесты пайплайна pr-review: createReviewPipeline с подменёнными github/engine/prescan —
// весь run() end-to-end без сети и LLM. Запуск: node --test ops/pr-review.pipeline.test.mjs
import './helpers/reference-profile.mjs';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { writeFile, readFile, realpath, rm, mkdtemp } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { defaultRustBin } from '../lib/rust-bin.mjs';

const { createReviewPipeline, loadReviewConfig, runGateResolution, MARKERS } = await import('../index.mjs');
const { buildGraphIndex } = await import('../lib/graphify.mjs');
const { createFindingsFormatter } = await import('../lib/findings.mjs');

const ENV = {
  OLLAMA_API_KEY: 'k',
  GITHUB_TOKEN: 't',
  REVIEW_MODE: 'consensus',
  OLLAMA_MODELS: 'm1,m2',
  REVIEW_OBSERVABILITY: '0',
  REVIEW_EXPORT: '0',
  REVIEW_AUTO_TRIAGE: '0',
  REVIEW_VERIFIER: '0',
};

const CODE_DIFF = `diff --git a/foo.ts b/foo.ts
--- a/foo.ts
+++ b/foo.ts
@@ -1,2 +1,3 @@
 const a = 1;
-const b = 2;
+const b = 3;
+export function foo() { return a; }
`;

const LOCK_DIFF = `diff --git a/package-lock.json b/package-lock.json
--- a/package-lock.json
+++ b/package-lock.json
@@ -1,1 +1,1 @@
-old
+new
`;

function mkDeps({ reviews, graphify = { buildBlastRadius: async () => [] }, verifyFindings, prescanFindings = [], notifyTelegram }) {
  const calls = { order: [], postReview: [], upsertSticky: [], deleteStaleInline: [], telegram: [], engineRuns: 0 };
  const deps = {
    log: () => {},
    die: (m) => { throw new Error(`die: ${m}`); },
    // Дерево репозитория не читаем: иначе тест зависел бы от `git ls-files` каталога запуска.
    repoFiles: async () => null,
    graphify,
    prescan: {
      run: async () => ({
        findings: prescanFindings, scanned: 0, skipped: 0, truncated: false,
        lintableTotal: 0, byTool: null, error: null, promptSection: '',
      }),
    },
    engine: {
      reviewAllModels: async () => { calls.engineRuns++; return reviews; },
      verifyFindings: verifyFindings || (async () => []),
    },
    github: {
      // На ПЕРВОМ прогоне PR sticky ещё нет: клиент обязан вернуть форму объекта, иначе
      // пайплайн падал на `priorSticky.findings.length` (critical из ревью #534).
      readPriorStickyData: async () => ({ findings: [], runs: [], sha: '' }),
      readPriorFindings: async () => [],
      deleteStaleInline: async (opts) => { calls.order.push('delete'); calls.deleteStaleInline.push(opts); return 0; },
      postReview: async (p) => { calls.order.push('post'); calls.postReview.push(p); return 555; },
      upsertSticky: async (body) => { calls.order.push('sticky'); calls.upsertSticky.push(body); return 'created'; },
    },
  };
  if (notifyTelegram) {
    deps.notifyTelegram = async (...args) => {
      calls.order.push('telegram');
      calls.telegram.push(args[2]);
      return notifyTelegram(...args);
    };
  }
  return { deps, calls };
}

async function runPipeline({
  diff, reviews, graphify, observabilityDir = '', env = {}, verifyFindings, prescanFindings, notifyTelegram,
  mutateDeps, dryRun = false,
}) {
  const tmp = join(tmpdir(), `pr-review-pipe-${process.pid}-${Math.random().toString(36).slice(2)}.patch`);
  await writeFile(tmp, diff);
  try {
    const cfg = loadReviewConfig({
      ...ENV,
      ...(observabilityDir ? { REVIEW_OBSERVABILITY: '1', REVIEW_OBSERVABILITY_DIR: observabilityDir } : {}),
      ...env,
    }, { dryRun, diffFile: tmp, repo: 'o/r', prNumber: 1 });
    const { deps, calls } = mkDeps({ reviews, graphify, verifyFindings, prescanFindings, notifyTelegram });
    mutateDeps?.(deps, calls);
    const code = await createReviewPipeline(cfg, deps).run();
    return { code, calls };
  } finally {
    await rm(tmp, { force: true });
  }
}

const criticalReview = {
  model: 'm1', summary: 'нашёл баг', verdict: 'changes_requested',
  findings: [{ file: 'foo.ts', line: 3, severity: 'critical', title: 'реальный баг', body: 'null pointer', confidence: 0.9, model: 'm1' }],
};

test('pipeline: critical с confidence≥0.8 → блок (exit 1), inline + sticky запощены', async () => {
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews: [criticalReview] });
  assert.equal(code, 1, 'блокирующий finding → exit 1');
  assert.equal(calls.engineRuns, 1);
  assert.equal(calls.postReview.length, 1);
  assert.equal(calls.postReview[0].inline[0].path, 'foo.ts');
  assert.equal(calls.postReview[0].inline[0].line, 3);
  assert.ok(calls.upsertSticky[0].includes('Merge заблокирован'));
});

test('pipeline: рабочее дерево не от этого PR → предупреждение в отчёте, решение гейта прежнее (REL-015)', async () => {
  const head = 'b'.repeat(40);
  const run = async (state) => {
    const cfg = loadReviewConfig(ENV, { dryRun: false, repo: 'o/r', prNumber: 1 });
    const { deps, calls } = mkDeps({ reviews: [criticalReview] });
    deps.github.loadDiff = async () => ({ pr: { number: 1, title: 't', html_url: '' }, headSha: head, diff: CODE_DIFF });
    deps.checkoutHasHead = async (sha) => { assert.equal(sha, head); return state; };
    return { code: await createReviewPipeline(cfg, deps).run(), sticky: calls.upsertSticky[0] };
  };
  const wrong = await run({ ok: false, head: 'a'.repeat(40) });
  assert.match(wrong.sticky, /Рабочее дерево не от этого PR: HEAD `aaaaaaa` не содержит `bbbbbbb`/);
  assert.equal(wrong.code, 1);
  const right = await run({ ok: true, head });
  assert.doesNotMatch(right.sticky, /Рабочее дерево/);
  assert.equal(right.code, 1);
});

test('pipeline: «модуля нет» о файле из дерева репозитория вне PR → снят как FP, merge не блокирует', async () => {
  const absent = {
    ...criticalReview,
    findings: [{ ...criticalReview.findings[0], title: 'импорт несуществующего модуля', body: "Cannot find module './bar'" }],
  };
  const withTree = await runPipeline({
    diff: CODE_DIFF, reviews: [absent],
    mutateDeps: (deps) => { deps.repoFiles = async () => ['foo.ts', 'bar.ts']; },
  });
  assert.equal(withTree.code, 0, 'bar.ts есть в дереве — блокер ложный');
  assert.ok(withTree.calls.upsertSticky[0].includes('Отфильтровано как известные FP (1)'));

  const noTree = await runPipeline({ diff: CODE_DIFF, reviews: [absent] });
  assert.equal(noTree.code, 1, 'дерево не прочитано — фильтр выключен, гейт как раньше');

  const broken = await runPipeline({
    diff: CODE_DIFF, reviews: [absent],
    mutateDeps: (deps) => { deps.repoFiles = async () => { throw new Error('git сломан'); }; },
  });
  assert.equal(broken.code, 1, 'сбой чтения дерева — fail-open: фильтр выключен, прогон не падает');
});

test('pipeline: post-then-delete — старые инлайны чистятся ПОСЛЕ постинга, новые исключены', async () => {
  const { calls } = await runPipeline({ diff: CODE_DIFF, reviews: [criticalReview] });
  assert.deepEqual(calls.order.slice(0, 2), ['post', 'delete'], 'порядок: postReview → deleteStaleInline');
  assert.equal(calls.deleteStaleInline[0].exceptReviewId, 555, 'свежий review исключён из чистки');
});

test('pipeline: только minor → exit 0, merge не блокируется', async () => {
  const minor = { ...criticalReview, findings: [{ ...criticalReview.findings[0], severity: 'minor' }] };
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews: [minor] });
  assert.equal(code, 0);
  assert.ok(calls.upsertSticky[0].includes('есть замечания'));
  assert.ok(!calls.upsertSticky[0].includes('Merge заблокирован'));
});

test('pipeline: все модели недоступны → fail-closed (exit 1), sticky с блоком merge', async () => {
  const reviews = [
    { model: 'm1', error: 'Ollama 500: boom internal detail' },
    { model: 'm2', error: 'Ollama 429: limit' },
  ];
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews });
  assert.equal(code, 1, 'REVIEW_LLM_REQUIRED=1 (default): без ревью merge заблокирован');
  assert.equal(calls.postReview.length, 0, 'inline не постится');
  assert.deepEqual(calls.order, ['delete', 'sticky'], 'без prescan inline чистка предшествует sticky');
  assert.ok(calls.upsertSticky[0].includes('недоступно'));
  assert.ok(calls.upsertSticky[0].includes('заблокирован'));
  assert.ok(calls.upsertSticky[0].includes('m1'), 'модель указана');
  assert.ok(calls.upsertSticky[0].includes('HTTP 500'), 'HTTP-статус санитизирован');
  assert.ok(calls.upsertSticky[0].includes('m2'), 'вторая модель указана');
  assert.ok(calls.upsertSticky[0].includes('HTTP 429'), 'ошибка второй модели видна');
  assert.ok(!calls.upsertSticky[0].includes('boom internal detail'));
});

test('pipeline: partial outage (одна модель упала) → результат доступной модели, exit 0', async () => {
  const reviews = [
    { model: 'm1', error: 'Ollama 500: boom internal detail' },
    { model: 'm2', summary: '', verdict: 'comment', findings: [{ file: 'foo.ts', line: 3, severity: 'minor', title: 'style', body: 'x', confidence: 0.9, model: 'm2' }] },
  ];
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews });
  assert.equal(code, 0, 'partial outage: доступная модель не нашла блокеров');
  assert.ok(calls.upsertSticky[0].includes('minor'));
});

test('pipeline: все модели недоступны + REVIEW_LLM_REQUIRED=0 → мягкий пропуск (exit 0)', async () => {
  const reviews = [
    { model: 'm1', error: 'Ollama 500: boom internal detail' },
    { model: 'm2', error: 'Ollama 429: limit' },
  ];
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews, env: { REVIEW_LLM_REQUIRED: '0' } });
  assert.equal(code, 0, 'fail-open: инфра-сбой merge не блокирует');
  assert.ok(calls.upsertSticky[0].includes('временно недоступно'));
  assert.ok(calls.upsertSticky[0].includes('не блокирует merge'));
});

test('pipeline: REVIEW_LLM_REQUIRED=0 + prescan block → prescan блокирует (exit 1)', async () => {
  const reviews = [
    { model: 'm1', error: 'Ollama 500: boom internal detail' },
    { model: 'm2', error: 'Ollama 429: limit' },
  ];
  const prescanFindings = [
    { file: 'foo.ts', line: 3, severity: 'critical', title: 'no-restricted-globals', body: 'x',
      model: 'eslint', confidence: 0.95, prescan: true, prescanBlock: true },
  ];
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews, prescanFindings, env: { REVIEW_LLM_REQUIRED: '0' } });
  assert.equal(code, 1, 'fail-open для LLM, но prescan-блокеры всё ещё блокируют');
  assert.ok(calls.upsertSticky[0].includes('no-restricted-globals'), 'prescan-блокер виден в sticky');
});

test('pipeline: prescanBlock=false с severity critical → не блокирует (флаг prescanBlock обязателен)', async () => {
  const reviews = [
    { model: 'm1', error: 'Ollama 500: boom internal detail' },
    { model: 'm2', error: 'Ollama 429: limit' },
  ];
  const prescanFindings = [
    { file: 'foo.ts', line: 3, severity: 'critical', title: 'style', body: 'x',
      model: 'eslint', confidence: 0.95, prescan: true, prescanBlock: false },
  ];
  const { code } = await runPipeline({ diff: CODE_DIFF, reviews, prescanFindings, env: { REVIEW_LLM_REQUIRED: '0' } });
  assert.equal(code, 0, 'critical prescan без prescanBlock не блокирует');
});

test('pipeline: в одной корзине advisory-prescan и LLM-блокер → exit code, sticky и verdict согласны (GATE-002)', async () => {
  // Prescan идёт в кластере первым и сам не блокирует: набор блокирующих кластеров, взятый
  // по первой находке группы, был бы пуст при exit 1 — sticky писал бы «есть замечания».
  const major = (model) => ({
    model, summary: 's', verdict: 'changes_requested',
    findings: [{ file: 'foo.ts', line: 3, severity: 'major', title: 'реальный баг', body: 'null pointer', confidence: 0.9, model }],
  });
  const prescanFindings = [
    { file: 'foo.ts', line: 2, severity: 'minor', title: 'style', body: 'x',
      model: 'eslint', confidence: 0.95, prescan: true, prescanBlock: false },
  ];
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-obs-'));
  try {
    const { code, calls } = await runPipeline({
      diff: CODE_DIFF, reviews: [major('m1'), major('m2')], prescanFindings, observabilityDir: dir,
    });
    assert.equal(code, 1);
    assert.ok(calls.upsertSticky[0].includes('Merge заблокирован'), 'sticky говорит то же, что exit code');
    const records = (await readFile(join(dir, 'pr-review-runs.jsonl'), 'utf8')).trim().split('\n').map(JSON.parse);
    const verdict = records.find((r) => r.type === 'verdict');
    assert.equal(verdict.blocked, true);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('pipeline: prescanBlock=true с severity minor → не блокирует (severity не в blockOn)', async () => {
  const reviews = [
    { model: 'm1', error: 'Ollama 500: boom internal detail' },
    { model: 'm2', error: 'Ollama 429: limit' },
  ];
  const prescanFindings = [
    { file: 'foo.ts', line: 3, severity: 'minor', title: 'style', body: 'x',
      model: 'eslint', confidence: 0.95, prescan: true, prescanBlock: true },
  ];
  const { code } = await runPipeline({ diff: CODE_DIFF, reviews, prescanFindings, env: { REVIEW_LLM_REQUIRED: '0' } });
  assert.equal(code, 0, 'minor prescan не блокирует, т.к. severity не в REVIEW_BLOCK_ON');
});

test('pipeline: LLM недоступен, но prescan нашёл critical → находки не теряются в sticky и экспорте', async () => {
  const reviews = [
    { model: 'm1', error: 'Ollama 429: limit' },
    { model: 'm2', error: 'Ollama 500: boom' },
  ];
  const prescanFindings = [
    { file: 'foo.ts', line: 3, severity: 'critical', title: 'no-restricted-globals', body: 'x',
      model: 'eslint', confidence: 0.95, prescan: true, prescanBlock: true },
  ];
  const exportDir = await mkdtemp(join(tmpdir(), 'pr-review-export-'));
  try {
    const { code, calls } = await runPipeline({
      diff: CODE_DIFF, reviews, prescanFindings,
      env: { REVIEW_EXPORT: '1', REVIEW_EXPORT_DIR: exportDir },
    });
    assert.equal(code, 1, 'fail-closed: exit 1');
    assert.equal(calls.postReview.length, 1, 'prescan-блокер публикуется inline даже при LLM-аутедже');
    assert.equal(calls.postReview[0].inline[0].path, 'foo.ts');
    assert.ok(calls.upsertSticky[0].includes('Prescan-находки'), 'prescan-секция в sticky');
    assert.ok(calls.upsertSticky[0].includes('no-restricted-globals'), 'конкретная находка видна');
    const json = await readFile(join(exportDir, 'orakul-ai-review.json'), 'utf8');
    const payload = JSON.parse(json);
    assert.equal(payload.blockers.length, 1, 'prescan-блокер попал в экспорт');
    assert.equal(payload.llmFailed, true, 'флаг LLM-аутеджа в экспорте');
  } finally {
    await rm(exportDir, { recursive: true, force: true });
  }
});

test('pipeline: fail-closed пишет llm/gate observability и пингует Telegram после sticky', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-fail-closed-'));
  const reviews = [
    { model: 'm1', error: 'Ollama 429: limit' },
    { model: 'm2', error: 'Ollama 500: boom' },
  ];
  try {
    const { code, calls } = await runPipeline({
      diff: CODE_DIFF,
      reviews,
      observabilityDir: dir,
      notifyTelegram: async () => {},
    });
    assert.equal(code, 1);
    assert.deepEqual(calls.order.slice(-2), ['sticky', 'telegram']);
    assert.equal(calls.telegram.length, 1, 'блокирующий LLM-аутедж уведомляет дежурного');
    assert.equal(calls.telegram[0].reason, 'fail-closed: LLM outage');
    const records = (await readFile(join(dir, 'pr-review-runs.jsonl'), 'utf8'))
      .trim().split('\n').map(JSON.parse);
    assert.ok(records.some((record) => record.type === 'llm_failed'));
    const gate = records.find((record) => record.type === 'gate');
    assert.equal(gate?.wouldBlock, true);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

// Дифф по РЕАЛЬНОМУ файлу репозитория: readChangedFiles читает рабочий каталог, а окна
// имеет смысл мерить только на файле, который длиннее порога и правится точечно.
// lib/config.mjs — 20+ КБ и 400+ строк, два хунка на противоположных концах.
const WINDOWED_DIFF = `diff --git a/lib/config.mjs b/lib/config.mjs
--- a/lib/config.mjs
+++ b/lib/config.mjs
@@ -30,1 +30,2 @@
 // контекст хунка
+const nearTheTop = 1;
@@ -400,1 +400,2 @@
 // контекст хунка
+const nearTheBottom = 2;
`;

/** Прогон с записью чанков и события plan: и то и другое читается только тут. */
async function runWindowed(env) {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-ctx-window-'));
  let chunks = null;
  try {
    await runPipeline({
      diff: WINDOWED_DIFF,
      reviews: [{ model: 'm1', summary: 'ок', findings: [] }],
      observabilityDir: dir,
      env,
      mutateDeps: (deps) => {
        const orig = deps.engine.reviewAllModels;
        deps.engine.reviewAllModels = async (cs, ctx) => { chunks = cs; return orig(cs, ctx); };
      },
    });
    const records = (await readFile(join(dir, 'pr-review-runs.jsonl'), 'utf8'))
      .trim().split('\n').map(JSON.parse);
    return { chunks, plan: records.find((r) => r.type === 'plan') };
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

test('pipeline: окна контекста режут вход чанков, blast-radius считается по полному файлу', async () => {
  const on = await runWindowed({});
  const off = await runWindowed({ REVIEW_CONTEXT_MARGIN: '0' });

  assert.equal(on.plan.contextWindows.margin, 40, 'дефолт RFC 07');
  assert.equal(on.plan.contextWindows.files, 1, 'lib/config.mjs длиннее порога и правится точечно');
  assert.ok(on.plan.contextWindows.after < on.plan.contextWindows.before,
    `контекст урезан: ${on.plan.contextWindows.before} → ${on.plan.contextWindows.after}`);
  assert.deepEqual(on.chunks[0].windowedPaths, ['lib/config.mjs']);
  assert.ok(on.plan.chunkPlan[0].context_chars < off.plan.chunkPlan[0].context_chars,
    'в чанк уехало меньше символов, чем без окон');

  // Порядок стадий (RFC 07, решение 4): символы blast-radius берутся из ПОЛНОГО текста.
  // Поставь окна раньше — и здесь молча станет меньше символов.
  assert.equal(on.plan.symbols, off.plan.symbols, 'blast-radius те же символы с окнами и без');
});

test('pipeline: REVIEW_CONTEXT_MARGIN=0 — контекст прежний, чанки без windowedPaths (откат)', async () => {
  const off = await runWindowed({ REVIEW_CONTEXT_MARGIN: '0' });
  assert.equal(off.plan.contextWindows.margin, 0, '0 — значащее значение, а не повод взять дефолт 40');
  assert.equal(off.plan.contextWindows.files, 0);
  assert.equal(off.plan.contextWindows.after, off.plan.contextWindows.before, 'ничего не урезано');
  assert.equal(off.chunks[0].windowedPaths, undefined, 'поля нет → карта PR про окна молчит');
  assert.equal(off.plan.chunkPlan[0].windowed_paths, 0);
});

test('export R9: fp/verifierStatus/actionabilityScore в артефакте, fp совпадает с футером sticky', async () => {
  // Регресс, ради которого тест написан: `fp` считался только внутри buildSummary — в список
  // для футера. В артефакт уходил тот же массив находок, но без отпечатка, и потребитель
  // (cod-doc ingest) откатывался на дедуп по заголовку: переформулированная находка на той же
  // строке считалась новой.
  const findings = [
    { file: 'foo.ts', line: 3, severity: 'critical', title: 'реальный баг', body: 'npe', confidence: 0.9 },
    { file: 'foo.ts', line: 2, severity: 'minor', title: 'магическое число', body: '', confidence: 0.9, suggestion: 'const B = 3' },
  ];
  const reviews = ['m1', 'm2'].map((model) => ({
    model, summary: 's', verdict: 'changes_requested',
    findings: findings.map((f) => ({ ...f, model })),
  }));
  const verifyFindings = async (candidates) => candidates.map((_, i) => ({ candidateIndex: i, decision: 'verified' }));
  const exportDir = await mkdtemp(join(tmpdir(), 'pr-review-export-fp-'));
  try {
    const { calls } = await runPipeline({
      diff: CODE_DIFF, reviews, verifyFindings,
      env: { REVIEW_EXPORT: '1', REVIEW_EXPORT_DIR: exportDir, REVIEW_VERIFIER: '1' },
    });
    const payload = JSON.parse(await readFile(join(exportDir, 'orakul-ai-review.json'), 'utf8'));
    assert.equal(payload.version, 5, 'версия артефакта поднята вместе с полями');

    const blocker = payload.findings.find((f) => f.severity === 'critical');
    assert.ok(blocker.fp, 'отпечаток кода в артефакте');
    assert.equal(blocker.verifierStatus, 'verified', 'вердикт verifier доезжает до артефакта');
    assert.ok(Number.isFinite(blocker.actionabilityScore), 'скор есть и у блокера, не только у поднятой advisory');

    const footerRaw = MARKERS.dataRe.exec(calls.upsertSticky[0]);
    assert.ok(footerRaw, 'машинный футер в sticky');
    const footerFp = new Map(
      JSON.parse(footerRaw[1].trim()).findings.map((f) => [`${f.file}:${f.line}`, f.fp]),
    );
    assert.ok(footerFp.size, 'футер несёт отпечатки');
    for (const f of payload.findings) {
      assert.equal(f.fp, footerFp.get(`${f.file}:${f.line}`),
        'артефакт и футер показывают ОДИН отпечаток: иначе carry-over и дедуп потребителя разъедутся');
    }
  } finally {
    await rm(exportDir, { recursive: true, force: true });
  }
});

test('runGateResolution: exported helper filters before resolving blockers', async () => {
  const finding = {
    file: 'foo.ts', line: 3, severity: 'critical', title: 'реальный баг', body: '',
    confidence: 0.9, model: 'm1',
  };
  const result = await runGateResolution({
    findings: [finding],
    changedPaths: ['foo.ts'],
    gate: { blockOn: ['critical', 'major'], blockSingle: ['critical'], consensusMin: 2, confidenceMin: 0.8 },
    log: () => {},
  });
  assert.equal(result.findings[0], finding);
  assert.equal(result.blockers.length, 1);
});

test('pipeline: дедлайн-пропуски чанков → пометка «охват частичный» в sticky', async () => {
  const reviews = [{ model: 'm1', summary: '', verdict: 'comment', findings: [], skippedChunks: 2 }];
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews });
  assert.equal(code, 0);
  assert.ok(calls.upsertSticky[0].includes('охват частичный'));
});

test('pipeline: router skip (lockfile-only) → LLM не вызывается, sticky «пропуск»', async () => {
  const { code, calls } = await runPipeline({ diff: LOCK_DIFF, reviews: [criticalReview] });
  assert.equal(code, 0);
  assert.equal(calls.engineRuns, 0, 'engine не вызывался');
  assert.equal(calls.postReview.length, 0);
  assert.ok(calls.upsertSticky[0].includes('пропуск LLM'));
});

test('pipeline: пустой blast-radius сохраняет измеримые причины в plan JSONL', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-blast-'));
  const metrics = {
    symbols_total: 1,
    symbols_resolved: 0,
    affected_nonempty: 0,
    graph_fresh: false,
    skip_reason: 'graph_stale',
    skip_reasons: { graph_stale: 1, symbol_unresolved: 1 },
  };
  try {
    await runPipeline({
      diff: CODE_DIFF,
      reviews: [{ model: 'm1', summary: '', verdict: 'comment', findings: [] }],
      graphify: { buildBlastRadius: async () => ({ blocks: [], metrics }) },
      observabilityDir: dir,
    });
    const records = (await readFile(join(dir, 'pr-review-runs.jsonl'), 'utf8'))
      .trim().split('\n').map(JSON.parse);
    const plan = records.find((record) => record.type === 'plan');
    assert.deepEqual(plan.blast_radius, metrics);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('pipeline: REVIEW_BLAST_REQUIRED=1 + нет графа → fail-closed до LLM (exit 1), sticky', async () => {
  const graphify = { buildBlastRadius: async () => ({ blocks: [], metrics: {
    symbols_total: 1, symbols_resolved: 0, affected_nonempty: 0, graph_fresh: null,
    graph_status: 'missing', skip_reason: 'graph_missing', skip_reasons: { graph_missing: 1 },
  } }) };
  const reviews = [{ model: 'm1', summary: '', verdict: 'comment', findings: [] }];
  const required = await runPipeline({ diff: CODE_DIFF, reviews, graphify, env: { REVIEW_BLAST_REQUIRED: '1' } });
  assert.equal(required.code, 1, 'без графа merge заблокирован');
  assert.equal(required.calls.engineRuns, 0, 'LLM не вызывался');
  assert.equal(required.calls.upsertSticky.length, 1);
  assert.ok(required.calls.upsertSticky[0].includes('graph_missing'));
  assert.ok(required.calls.upsertSticky[0].includes('REVIEW_BLAST_REQUIRED=1'));

  const optional = await runPipeline({ diff: CODE_DIFF, reviews, graphify });
  assert.equal(optional.code, 0, 'дефолт 0: отсутствие графа — fail-open');
  assert.equal(optional.calls.engineRuns, 1);
});

test('pipeline: REVIEW_BLAST_REQUIRED=1 + граф есть, зависимых нет → обычный прогон', async () => {
  const graphify = { buildBlastRadius: async () => ({ blocks: [], metrics: {
    symbols_total: 1, symbols_resolved: 1, affected_nonempty: 0, graph_fresh: true,
    graph_status: 'fresh', skip_reason: 'no_dependents', skip_reasons: { no_dependents: 1 },
  } }) };
  const reviews = [{ model: 'm1', summary: '', verdict: 'comment', findings: [] }];
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews, graphify, env: { REVIEW_BLAST_REQUIRED: '1' } });
  assert.equal(code, 0);
  assert.equal(calls.engineRuns, 1);
});

const thirteenCriticals = () => Array.from({ length: 13 }, (_, i) => ({
  file: 'foo.ts', line: i + 1, severity: 'critical', title: `баг ${i + 1}`, body: '', confidence: 0.9, model: 'm1',
}));
const verifyAllBatch = async (candidates) => candidates.map((_, i) => ({ candidateIndex: i, decision: 'verified' }));

test('pipeline: verifier — 13-я находка уходит вторым батчем и блокирует наравне с первыми (RFC 17)', async () => {
  const reviews = [{ model: 'm1', summary: 's', verdict: 'changes_requested', findings: thirteenCriticals() }];
  const batchSizes = [];
  const verifyFindings = async (candidates) => { batchSizes.push(candidates.length); return verifyAllBatch(candidates); };
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews, verifyFindings, env: { REVIEW_VERIFIER: '1' } });
  assert.equal(code, 1);
  assert.deepEqual(batchSizes, [12, 1], 'кап одного вызова держится, хвост — отдельным батчем');
  const md = calls.upsertSticky[0];
  assert.ok(md.includes('🔴13 🟠0 🟡0'), 'все 13 critical проверены, ни одна не понижена как overflow');
});

test('pipeline: verifier — вердикт второго батча ложится на свою находку, а не на находку первого', async () => {
  const reviews = [{ model: 'm1', summary: 's', verdict: 'changes_requested', findings: thirteenCriticals() }];
  let batch = 0;
  // второй батч отклоняет свой единственный кандидат (индекс 0 внутри батча)
  const verifyFindings = async (candidates) => (batch++ === 0
    ? verifyAllBatch(candidates)
    : [{ candidateIndex: 0, decision: 'rejected', reason: 'нет бага' }]);
  const { calls } = await runPipeline({ diff: CODE_DIFF, reviews, verifyFindings, env: { REVIEW_VERIFIER: '1' } });
  const md = calls.upsertSticky[0];
  // 🔴12, а не 🔴11: rejected с индексом 0 второго батча не лёг на индекс 0 первого
  assert.ok(md.includes('🔴12'), 'первые 12 подтверждены');
  assert.ok(!md.includes('баг 13'), '13-я отклонена своим вердиктом');
});

// BLV-015, Orakul #1186: модель пропустила кандидата и дальше считала на единицу меньше.
test('pipeline: verifier — вердикт со сбитым номером уходит к находке, чьё место он назвал', {
  skip: existsSync(defaultRustBin('verifier')) ? false : 'нужен Rust-бинарь verifier (rust-owned)',
}, async () => {
  const reviews = [{ model: 'm1', summary: 's', verdict: 'changes_requested', findings: thirteenCriticals().slice(0, 4) }];
  const verifyFindings = async () => [
    { candidateIndex: 0, at: 'foo.ts:1', decision: 'rejected', reason: 'нет бага' },
    { candidateIndex: 1, at: 'foo.ts:3', decision: 'rejected', reason: 'нет бага' },
    { candidateIndex: 2, at: 'foo.ts:4', decision: 'verified', reason: 'баг есть' },
  ];
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews, verifyFindings, env: { REVIEW_VERIFIER: '1' } });
  assert.equal(code, 1);
  const md = calls.upsertSticky[0];
  assert.ok(md.includes('🔴1 🟠0 🟡1'), 'подтверждена одна, пропущенная — minor');
  assert.ok(md.includes('баг 4') && md.includes('баг 2'));
  assert.ok(!md.includes('баг 3') && !md.includes('баг 1'), 'отклонённые сняты');
});

test('pipeline: verifier strict — сверх капа × батчей (REVIEW_VERIFIER_BATCHES=1) 13-я понижается до minor', async () => {
  const reviews = [{ model: 'm1', summary: 's', verdict: 'changes_requested', findings: thirteenCriticals() }];
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF, reviews, verifyFindings: verifyAllBatch, env: { REVIEW_VERIFIER: '1', REVIEW_VERIFIER_BATCHES: '1' },
  });
  assert.equal(code, 1, '12 верифицированных critical блокируют');
  const md = calls.upsertSticky[0];
  assert.ok(md.includes('🔴12'), '12 critical после verifier');
  assert.ok(md.includes('🟡1'), '13-я находка (overflow капа) → minor');
});

test('pipeline: verifier — сбой хвостового батча не отменяет вердикты первого', async () => {
  const reviews = [{ model: 'm1', summary: 's', verdict: 'changes_requested', findings: thirteenCriticals() }];
  let batch = 0;
  const verifyFindings = async (candidates) => {
    if (batch++ > 0) throw new Error('rate limit');
    return candidates.map((_, i) => ({ candidateIndex: i, decision: i === 0 ? 'rejected' : 'verified' }));
  };
  const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews, verifyFindings, env: { REVIEW_VERIFIER: '1' } });
  assert.equal(code, 1);
  const md = calls.upsertSticky[0];
  assert.ok(md.includes('🔴11'), '11 подтверждены, 1 отклонён в первом батче');
  assert.ok(md.includes('🟡1'), 'непроверенный хвост → minor, как сверх капа');
});

test('pipeline: sticky throw после postReview — ошибка не молчит (inline уже ушёл)', async () => {
  let calls;
  await assert.rejects(
    () => runPipeline({
      diff: CODE_DIFF,
      reviews: [criticalReview],
      mutateDeps: (deps, c) => {
        calls = c;
        deps.github.upsertSticky = async (body) => {
          c.order.push('sticky');
          c.upsertSticky.push(body);
          throw new Error('GitHub 502: sticky upsert failed');
        };
      },
    }),
    /sticky upsert failed/,
  );
  assert.deepEqual(calls.order.slice(0, 2), ['post', 'delete'], 'inline успел уйти до sticky');
  assert.ok(calls.order.includes('sticky'), 'upsertSticky вызывался и упал');
});

// --- инкрементальный прогон (RFC 05) ---

const TWO_FILE_DIFF = `diff --git a/foo.ts b/foo.ts
--- a/foo.ts
+++ b/foo.ts
@@ -1,2 +1,3 @@
 const a = 1;
-const b = 2;
+const b = 3;
+export function foo() { return a; }
diff --git a/bar.ts b/bar.ts
--- a/bar.ts
+++ b/bar.ts
@@ -1,1 +1,2 @@
 const c = 1;
+export function bar() { return c; }
`;

// Дифф, в котором изменился ТОЛЬКО foo.ts: вход по bar.ts побайтово тот же.
const TWO_FILE_DIFF_V2 = TWO_FILE_DIFF.replace('const b = 3;', 'const b = 4;');

const barCritical = {
  model: 'm1', summary: 'нашёл баг в bar', verdict: 'changes_requested',
  findings: [{
    file: 'bar.ts', line: 2, severity: 'critical', title: 'блокер в bar', body: 'детали',
    confidence: 0.9, model: 'm1', quote: 'export function bar() { return c; }',
  }],
};

async function runIncremental(diff, stateFile, extraEnv = {}, reviews = [barCritical]) {
  return runPipeline({
    diff,
    reviews,
    env: { REVIEW_INCREMENTAL: '1', REVIEW_INCREMENTAL_STATE: stateFile, ...extraEnv },
  });
}

test('инкрементально: неизменившийся файл не ревьюится заново, его блокер переносится', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-incr-'));
  const stateFile = join(dir, 'state.json');
  try {
    const first = await runIncremental(TWO_FILE_DIFF, stateFile);
    assert.equal(first.code, 1, 'первый прогон блокирует');
    assert.equal(first.calls.engineRuns, 1);
    const state = JSON.parse(await readFile(stateFile, 'utf8'));
    assert.equal(state.findings.length, 1, 'находка сохранена для переноса');
    assert.ok(state.hashes['bar.ts'] && state.hashes['foo.ts'], 'хэши входа по обоим файлам');

    const noFindings = { model: 'm1', summary: 'по foo чисто', verdict: 'comment', findings: [] };
    const second = await runIncremental(TWO_FILE_DIFF_V2, stateFile, {}, [noFindings]);
    assert.equal(second.code, 1, 'блокер по неизменившемуся файлу НЕ потерян');
    const sticky = second.calls.upsertSticky[0];
    assert.ok(sticky.includes('блокер в bar'), 'перенесённая находка в отчёте');
    assert.ok(sticky.includes('Инкрементальный прогон'), 'в отчёте сказано, что часть PR не ревьюилась заново');
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('инкрементально: изменившийся файл теряет прошлую находку — её решает свежий прогон', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-incr2-'));
  const stateFile = join(dir, 'state.json');
  try {
    const fooCritical = {
      model: 'm1', summary: 'баг в foo', verdict: 'changes_requested',
      findings: [{
        file: 'foo.ts', line: 3, severity: 'critical', title: 'блокер в foo', body: 'детали',
        confidence: 0.9, model: 'm1',
      }],
    };
    await runIncremental(TWO_FILE_DIFF, stateFile, {}, [fooCritical]);
    const clean = { model: 'm1', summary: 'чисто', verdict: 'approve', findings: [] };
    const second = await runIncremental(TWO_FILE_DIFF_V2, stateFile, {}, [clean]);
    assert.equal(second.code, 0, 'находка по изменённому файлу не переносится — блокировки нет');
    assert.ok(!second.calls.upsertSticky[0].includes('блокер в foo'), 'старая находка не всплыла');
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('инкрементально: смена конфигурации заставляет прогон быть полным', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-incr3-'));
  const stateFile = join(dir, 'state.json');
  try {
    await runIncremental(TWO_FILE_DIFF, stateFile);
    const noFindings = { model: 'm1', summary: 'чисто', verdict: 'comment', findings: [] };
    const second = await runIncremental(TWO_FILE_DIFF, stateFile, { OLLAMA_MODELS: 'm3,m4' }, [noFindings]);
    assert.equal(second.code, 0, 'перенос не выполнен: прогон полный, находок нет');
    assert.ok(!second.calls.upsertSticky[0].includes('Инкрементальный прогон'));
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('инкрементально: без изменений LLM не вызывается, отчёт собран из переноса', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-incr4-'));
  const stateFile = join(dir, 'state.json');
  try {
    await runIncremental(TWO_FILE_DIFF, stateFile);
    const second = await runIncremental(TWO_FILE_DIFF, stateFile, {}, []);
    assert.equal(second.calls.engineRuns, 0, 'ни одного вызова движка');
    assert.equal(second.code, 1, 'перенесённый блокер по-прежнему блокирует');
    assert.ok(second.calls.upsertSticky[0].includes('блокер в bar'));
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('инкрементально: выключено по умолчанию — состояние не пишется', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-incr5-'));
  const stateFile = join(dir, 'state.json');
  try {
    await runPipeline({
      diff: TWO_FILE_DIFF,
      reviews: [barCritical],
      env: { REVIEW_INCREMENTAL_STATE: stateFile },
    });
    await assert.rejects(() => readFile(stateFile, 'utf8'), 'файла состояния нет');
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

// Существующие инкрементальные тесты гоняются в REVIEW_MODE=consensus / REVIEW_VERIFIER=0:
// applyRefutation и Pass B не вызываются, и перенос «до» них не падал бы. Этот кейс —
// ровно тот, из-за которого carry стоит после verifier: во втором прогоне жюри по bar
// молчит, strict без вердикта опустил бы подтверждённый блокер до minor.
test('инкрементально: перенесённый блокер переживает verifier strict второго прогона', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-incr-ver-'));
  const stateFile = join(dir, 'state.json');
  const verifyAll = async (candidates) => candidates.map((_, i) => ({ candidateIndex: i, decision: 'verified' }));
  try {
    const first = await runPipeline({
      diff: TWO_FILE_DIFF,
      reviews: [barCritical],
      verifyFindings: verifyAll,
      env: {
        REVIEW_INCREMENTAL: '1',
        REVIEW_INCREMENTAL_STATE: stateFile,
        REVIEW_VERIFIER: '1',
      },
    });
    assert.equal(first.code, 1, 'первый прогон: verifier подтвердил блокер');

    const second = await runPipeline({
      diff: TWO_FILE_DIFF_V2,
      reviews: [{ model: 'm1', summary: 'по foo чисто', verdict: 'comment', findings: [] }],
      verifyFindings: async () => [],
      env: {
        REVIEW_INCREMENTAL: '1',
        REVIEW_INCREMENTAL_STATE: stateFile,
        REVIEW_VERIFIER: '1',
      },
    });
    assert.equal(second.code, 1,
      'если carry был бы до Pass B, пустые вердикты + REVIEW_VERIFIER_STRICT опустили бы бар до minor');
    assert.ok(second.calls.upsertSticky[0].includes('блокер в bar'));
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('инкрементально: находка без вердикта из-за сбоя verifier не переносится — файл ревьюится заново (RFC 18)', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-incr-vu-'));
  const stateFile = join(dir, 'state.json');
  const env = { REVIEW_INCREMENTAL: '1', REVIEW_INCREMENTAL_STATE: stateFile, REVIEW_VERIFIER: '1' };
  try {
    const first = await runPipeline({
      diff: TWO_FILE_DIFF, reviews: [structuredClone(barCritical)], env,
      verifyFindings: async () => { throw new Error('503'); },
    });
    assert.equal(first.code, 1, 'degraded-блок: verifier недоступен');

    const reviewedPaths = [];
    const second = await runPipeline({
      diff: TWO_FILE_DIFF_V2, reviews: [structuredClone(barCritical)], env,
      verifyFindings: async (c) => c.map((_, i) => ({ candidateIndex: i, decision: 'verified' })),
      mutateDeps: (deps) => {
        const inner = deps.engine.reviewAllModels;
        deps.engine.reviewAllModels = async (chunks, ctx) => {
          for (const c of chunks) reviewedPaths.push(...(c.paths || []));
          return inner(chunks, ctx);
        };
      },
    });
    assert.ok(reviewedPaths.includes('bar.ts'),
      'bar.ts не изменился, но его находка не прошла verifier — файл обязан уйти в LLM заново, а не в перенос');
    assert.equal(second.code, 1);
    assert.ok(second.calls.upsertSticky[0].includes('нужны правки'), 'теперь блокер подтверждён verifier\'ом');
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

// ---------------------------------------------------------------------------
// Порог допуска advisory к verifier'у (P1, docs/review-quality.md §2.2)
// ---------------------------------------------------------------------------

// minor в логическом файле с confidence ≥ 0.8 и предложенным фиксом: confidence(+1) +
// suggestion(+1) + logicFile(+1) = 3 балла при пороге маршрута 4. Ровно тот класс находок,
// который в замере R2 не доезжал ни до verifier'а, ни до строки.
//
// Фабрика, а не константа: пайплайн ходит по ТЕМ ЖЕ объектам находок (маршрут и verifier
// пишут вердикты прямо в них), поэтому общий литерал протёк бы вердиктом из теста в тест.
const advisoryMinorReview = () => ({
  model: 'm1', summary: 'мелочь', verdict: 'comment',
  findings: [{
    file: 'foo.ts', line: 2, severity: 'minor', title: 'магическое число', body: 'вынести в константу',
    confidence: 0.9, suggestion: 'const B = 3;', model: 'm1',
  }],
});

/** Прогон с перехватом того, что реально ушло в engine.verifyFindings. */
// RFC 21: blast-находка о caller'е вне PR. foo.ts меняется в CODE_DIFF, lib/caller.ts — нет.
const BLAST_BLOCK = '- `foo` → 1 dependents outside the diff: `useFoo()` @ lib/caller.ts:5 [calls][EXTRACTED] cross-community';
const blastGraphify = { buildBlastRadius: async () => [BLAST_BLOCK] };
const CALLER_ENTRY = `### lib/caller.ts\n\`\`\`\n${Array.from({ length: 60 }, (_, i) => (i === 4 ? 'const r = foo(1, 2);' : `// ${i + 1}`)).join('\n')}\n\`\`\``;
const emptyReview = () => ({ model: 'm1', summary: '', verdict: 'comment', findings: [] });

async function runBlastVerify({ env = {}, readOutsideFile, verdict = 'verified', verdicts, observabilityDir = '' } = {}) {
  const seen = [];
  const reads = [];
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF,
    reviews: [emptyReview()],
    graphify: blastGraphify,
    observabilityDir,
    verifyFindings: async (candidates, ctx) => {
      seen.push({ candidates: candidates.map((c) => ({ file: c.file, source: c.source })), ctx });
      if (verdicts) return verdicts(candidates);
      return candidates.map((_, i) => ({
        candidateIndex: i, decision: verdict, reason: 'r', ...(verdict === 'downgrade' ? { severity: 'minor' } : {}),
      }));
    },
    env: { REVIEW_VERIFIER: '1', ...env },
    mutateDeps: (deps) => {
      deps.readOutsideFile = async (path) => { reads.push(path); return readOutsideFile ? readOutsideFile(path) : null; };
    },
  });
  return { code, calls, seen, reads };
}

test('blast-verify (RFC 21): verifier видит окно файла вызывающего кода и хунк символа', async () => {
  const { seen, reads } = await runBlastVerify({
    env: { REVIEW_BLAST_VERIFY: '1' },
    readOutsideFile: async () => CALLER_ENTRY,
  });
  assert.deepEqual(reads, ['lib/caller.ts'], 'файл вне PR прочитан один раз');
  assert.equal(seen.length, 1);
  assert.deepEqual(seen[0].candidates, [{ file: 'lib/caller.ts', source: 'blast-radius' }]);
  assert.ok(seen[0].ctx.fileContents.includes('const r = foo(1, 2);'), 'строка вызова в контексте verifier\'а');
  assert.ok(seen[0].ctx.annotated.includes('export function foo()'), 'хунк, где меняется символ');
});

test('blast-verify (RFC 21): строка из графа мимо вызова — находка переносится на вызов символа', async () => {
  // Граф ставит ребро на строку 1 (импорт), сам вызов `foo(` — на строке 40.
  const lines = Array.from({ length: 60 }, (_, i) => `// ${i + 1}`);
  lines[0] = "import { foo } from '../foo';";
  lines[39] = 'const r = foo(1, 2);';
  const entry = `### lib/caller.ts\n\`\`\`\n${lines.join('\n')}\n\`\`\``;
  const seen = [];
  await runPipeline({
    diff: CODE_DIFF,
    reviews: [emptyReview()],
    graphify: { buildBlastRadius: async () => [BLAST_BLOCK.replace('lib/caller.ts:5', 'lib/caller.ts:1')] },
    verifyFindings: async (candidates, ctx) => {
      seen.push({ lines: candidates.map((c) => [c.line, c.blastGraphLine]), ctx });
      return candidates.map((_, i) => ({ candidateIndex: i, decision: 'rejected', reason: 'r' }));
    },
    env: { REVIEW_VERIFIER: '1', REVIEW_BLAST_VERIFY: '1' },
    mutateDeps: (deps) => { deps.readOutsideFile = async () => entry; },
  });
  assert.deepEqual(seen[0].lines, [[40, 1]], 'находка на строке вызова, строка графа сохранена');
  assert.ok(seen[0].ctx.fileContents.includes('const r = foo(1, 2);'), 'окно verifier\'а стоит на вызове');
});

test('blast-verify (BLV-010): символ в файле только импортирован — minor без verifier\'а', async () => {
  // .jsx → .tsx при резолвере сборки: импортёр со старым путём, использования нет.
  const entry = `### lib/caller.ts\n\`\`\`\nimport { foo } from '../foo.js';\nexport const bar = 1;\n\`\`\``;
  const { code, seen, reads } = await runBlastVerify({
    env: { REVIEW_BLAST_VERIFY: '1' }, readOutsideFile: async () => entry,
  });
  assert.deepEqual(reads, ['lib/caller.ts']);
  assert.equal(seen.length, 0, 'нечего проверять: контракт на импорте не проявляется');
  assert.equal(code, 0);
});

test('blast-verify (BLV-010): React-компонент — находка на JSX-теге, а не на строке импорта', async () => {
  const lines = Array.from({ length: 40 }, (_, i) => `// ${i + 1}`);
  lines[0] = "import Foo from './Foo.jsx';";
  lines[29] = '  return <Foo value={1} />;';
  const entry = `### lib/caller.ts\n\`\`\`\n${lines.join('\n')}\n\`\`\``;
  const seen = [];
  await runPipeline({
    diff: CODE_DIFF,
    reviews: [emptyReview()],
    graphify: { buildBlastRadius: async () => [BLAST_BLOCK.replace('`foo`', '`Foo`').replace('lib/caller.ts:5', 'lib/caller.ts:1')] },
    verifyFindings: async (candidates) => {
      seen.push(candidates.map((c) => [c.line, c.blastGraphLine]));
      return candidates.map((_, i) => ({ candidateIndex: i, decision: 'rejected', reason: 'r' }));
    },
    env: { REVIEW_VERIFIER: '1', REVIEW_BLAST_VERIFY: '1' },
    mutateDeps: (deps) => { deps.readOutsideFile = async () => entry; },
  });
  assert.deepEqual(seen[0], [[30, 1]]);
});

test('blast-verify (RFC 21): файл вызывающего кода не прочитан → minor/unverified, verifier его не получает', async () => {
  const { code, seen, reads, calls } = await runBlastVerify({ env: { REVIEW_BLAST_VERIFY: '1' } });
  assert.deepEqual(reads, ['lib/caller.ts']);
  assert.equal(seen.length, 0, 'без доказательства кандидат не занимает слот verifier\'а');
  assert.equal(code, 0, 'merge не блокируется');
  assert.ok(!calls.upsertSticky[0].includes('Merge заблокирован'));
});

test('blast-verify (RFC 21): REVIEW_BLAST_VERIFY=0 — файлы вне PR не читаются', async () => {
  const { reads } = await runBlastVerify({ env: { REVIEW_BLAST_VERIFY: '0' }, readOutsideFile: async () => CALLER_ENTRY });
  assert.deepEqual(reads, [], 'при 0 нынешнее поведение без лишнего чтения');
});

// BLV-014: находка — только о символе, который PR изменил. Файлы реальные (contentMap читается
// с диска), поэтому прогон идёт из временного каталога.
const skipNoContract = !existsSync(defaultRustBin('diff')) || process.env.AI_REVIEWER_DIFF_FORCE_JS === '1'
  ? 'classifyBlastSymbols — только Rust (бинарь diff)' : false;

async function runBlastChange({ before, after, caller }) {
  const root = await realpath(await mkdtemp(join(tmpdir(), 'pr-review-blast-change-')));
  const obsDir = join(root, 'obs');
  const prevCwd = process.cwd();
  const lines = (text, sign) => text.split('\n').map((l) => `${sign}${l}`).join('\n');
  const asked = [];
  const seen = [];
  try {
    await writeFile(join(root, 'foo.ts'), after);
    process.chdir(root);
    const { calls } = await runPipeline({
      diff: `diff --git a/foo.ts b/foo.ts\n--- a/foo.ts\n+++ b/foo.ts\n@@ -1,${before.split('\n').length} +1,${after.split('\n').length} @@\n`
        + `${lines(before, '-')}\n${lines(after, '+')}`,
      reviews: [emptyReview()],
      observabilityDir: obsDir,
      graphify: {
        buildBlastRadius: async (symbols) => {
          asked.push(...symbols);
          return symbols.includes('foo') ? [BLAST_BLOCK] : [];
        },
      },
      verifyFindings: async (candidates) => {
        seen.push(...candidates.map((c) => c.blastChange));
        return candidates.map((_, i) => ({ candidateIndex: i, decision: 'downgrade', severity: 'minor', reason: 'r' }));
      },
      env: { REVIEW_VERIFIER: '1', REVIEW_BLAST_VERIFY: '1' },
      mutateDeps: (deps) => { deps.readOutsideFile = async () => `### lib/caller.ts\n\`\`\`\n${caller}\n\`\`\``; },
    });
    const plan = (await readFile(join(obsDir, 'pr-review-runs.jsonl'), 'utf8'))
      .trim().split('\n').map(JSON.parse).find((r) => r.type === 'plan');
    return { asked, seen, plan, inReport: calls.upsertSticky[0].includes('Code outside the PR depends on') };
  } finally {
    process.chdir(prevCwd);
    await rm(root, { recursive: true, force: true });
  }
}

// RFC 25: случай Orakul #1186 — «нет rate limit», а он подключён в другом файле.
async function runCallees(env, { broken = false } = {}) {
  const FILES = {
    'server/telemetry.ts': "import { parseBatch } from './body.js';\nexport function register(app) {\n  app.post('/api/pos/telemetry', async (req, res) => {\n    res.json(parseBatch(req.body));\n  });\n}",
    'server/body.ts': 'export function parseBatch(raw) {\n  if (!Array.isArray(raw)) throw new Error("bad");\n  return raw;\n}',
    'server.ts': "import * as telemetry from './server/telemetry.js';\napp.use('/api/pos/telemetry', rateLimit({ max: 120 }));\ntelemetry.register(app);",
  };
  const file = 'server/telemetry.ts';
  const lines = FILES[file].split('\n');
  const graphIndex = buildGraphIndex({
    nodes: Object.keys(FILES).map((p) => ({ id: p, label: p.split('/').pop(), source_file: p })),
    links: [{ source: 'server.ts', target: file, relation: 'imports_from' }],
  });
  const root = await realpath(await mkdtemp(join(tmpdir(), 'pr-review-callees-')));
  const seen = [];
  const reads = [];
  try {
    await runPipeline({
      diff: `diff --git a/${file} b/${file}\n--- a/${file}\n+++ b/${file}\n@@ -1,${lines.length - 1} +1,${lines.length} @@\n`
        + lines.map((l, i) => `${i === 3 ? '+' : ' '}${l}`).join('\n'),
      reviews: [{
        model: 'm1', summary: '', verdict: 'request_changes',
        findings: [{ file, line: 4, severity: 'major', title: 'No rate limit on telemetry', body: 'b', confidence: 0.9 }],
      }],
      observabilityDir: root,
      graphify: { buildBlastRadius: async () => ({ blocks: [], metrics: {}, graphIndex }) },
      verifyFindings: async (candidates, ctx) => {
        seen.push(ctx);
        return candidates.map((_, i) => ({ candidateIndex: i, decision: 'rejected', reason: 'r' }));
      },
      env: { REVIEW_VERIFIER: '1', REVIEW_INCREMENTAL_STATE: join(root, 'state.json'), ...env },
      mutateDeps: (deps) => {
        deps.readOutsideFile = async (path) => {
          reads.push(path);
          if (broken) throw new Error('EIO');
          return FILES[path] ? `### ${path}\n\`\`\`\n${FILES[path]}\n\`\`\`` : null;
        };
      },
    });
    const events = (await readFile(join(root, 'pr-review-runs.jsonl'), 'utf8')).trim().split('\n').map(JSON.parse);
    const state = env.REVIEW_INCREMENTAL ? JSON.parse(await readFile(join(root, 'state.json'), 'utf8')) : null;
    return { seen, reads, state, event: events.find((r) => r.type === 'verifier_callees'), verdicts: events.find((r) => r.type === 'verifier') };
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

test('callees (RFC 25): rate limit из другого файла попадает во вход verifier\'а', { skip: skipNoContract }, async () => {
  const { seen, event, verdicts } = await runCallees({ REVIEW_VERIFIER_CALLEES: '1' });
  assert.equal(seen.length, 1);
  assert.match(seen[0].referencedCode, /2: app\.use\('\/api\/pos\/telemetry', rateLimit\(\{ max: 120 \}\)\);/);
  assert.match(seen[0].referencedCode, /`parseBatch` — server\/body\.ts:1\nexport function parseBatch/);
  assert.deepEqual([event.bodies, event.mounts, event.dropped, event.unresolved], [1, 1, 0, 0]);
  assert.ok(verdicts, 'событие verifier записано');
  // По этим полям отчёт метрик сравнивает прогоны с блоком и без (RFC 25, шаг 2).
  assert.deepEqual([verdicts.callees, typeof verdicts.pr, verdicts.bySource], [true, 'number', { llm: { rejected: 1 } }]);
  assert.equal((await runCallees({})).verdicts.callees, false);
});

test('callees (RFC 25): нечитаемый файл — не «нет файла», двойник рядом не подставляется', { skip: skipNoContract }, async () => {
  const { collectCallees } = await import('../lib/callees.mjs');
  const files = { 'src/a.ts': "import { guard } from './guard.js';\nguard();", 'src/guard.js': 'export function guard() {}' };
  const run = (tsFile) => collectCallees([{ index: 0, file: 'src/a.ts', line: 2, title: 't', body: '' }], {
    read: async (path) => {
      if (path === 'src/guard.ts') return tsFile();
      return files[path] ? `### ${path}\n\`\`\`\n${files[path]}\n\`\`\`` : null;
    },
  });
  assert.match((await run(() => null)).text, /`guard` — src\/guard\.js:1/);
  const hidden = await run(() => { throw new Error('symlink'); });
  assert.deepEqual([hidden.text, hidden.metrics.unresolved], ['', 1]);
});

test('callees (RFC 25): находка снята по коду другого файла — её файл не считается просмотренным', { skip: skipNoContract }, async () => {
  const on = await runCallees({ REVIEW_VERIFIER_CALLEES: '1', REVIEW_INCREMENTAL: '1' });
  assert.deepEqual(Object.keys(on.state.hashes), []);
  const off = await runCallees({ REVIEW_INCREMENTAL: '1' });
  assert.deepEqual(Object.keys(off.state.hashes), ['server/telemetry.ts']);
});

test('callees (RFC 25): выключено — файлы не читаются; сбой чтения — вердикт как раньше', { skip: skipNoContract }, async () => {
  const off = await runCallees({});
  assert.deepEqual([off.reads, off.seen[0].referencedCode, off.event], [[], undefined, undefined]);
  const broken = await runCallees({ REVIEW_VERIFIER_CALLEES: '1' }, { broken: true });
  assert.equal(broken.seen.length, 1, 'verifier вызван');
  assert.equal(broken.seen[0].referencedCode, undefined);
  assert.equal(broken.event.bodies, 0);
});

// RFC 26: случаи Orakul #624 и #661 — верная находка об обходе входа вышла как minor.
const skipNoFloor = existsSync(defaultRustBin('findings')) ? false : 'нужен Rust-бинарь findings (rust-owned, RFC 26)';
const ANY_PASSWORD = 'Пустой expected-хэш при verifyPassword может пройти на любой пароль';

async function runFloor(finding, { decision = 'verified', env = {}, others = [] } = {}) {
  const root = await realpath(await mkdtemp(join(tmpdir(), 'pr-review-floor-')));
  const file = finding.file || 'server/util/password.ts';
  const candidates = [];
  try {
    const { code, calls } = await runPipeline({
      diff: `diff --git a/${file} b/${file}\n--- a/${file}\n+++ b/${file}\n@@ -1,1 +1,3 @@\n a\n+b\n+c\n${CODE_DIFF}`, // код рядом: PR из одного .conf роутер не отдаёт модели
      reviews: [{
        model: 'moa', summary: '', verdict: 'comment',
        findings: [{ line: 2, severity: 'minor', title: ANY_PASSWORD, body: 'b', confidence: 0.9, model: 'moa', ...finding, file },
          ...others.map((f) => ({ file, body: 'b', confidence: 0.9, model: 'moa', ...f }))],
      }],
      observabilityDir: root,
      verifyFindings: async (list) => {
        candidates.push(...list.map((f) => ({ title: f.title, severity: f.severity })));
        return list.flatMap((f, i) => {
          const d = typeof decision === 'function' ? decision(f) : decision;
          return d ? [{ candidateIndex: i, decision: d, reason: 'r' }] : [];
        });
      },
      env: { REVIEW_MODE: 'moa', REVIEW_VERIFIER: '1', REVIEW_EXPORT: '1', REVIEW_EXPORT_DIR: root, ...env },
    });
    const events = (await readFile(join(root, 'pr-review-runs.jsonl'), 'utf8')).trim().split('\n').map(JSON.parse);
    const { findings } = JSON.parse(await readFile(join(root, 'orakul-ai-review.json'), 'utf8'));
    return {
      code, candidates, exported: findings[0], event: events.find((r) => r.type === 'severity_raised'),
      inline: calls.postReview.flatMap((p) => p.inline).map((c) => c.body).join('\n'),
    };
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

for (const [name, finding, rule] of [
  ['#624, любой пароль', {}, 'any_credential'],
  ['#661, Storybook без входа', { file: 'deploy/nginx-storybook.conf', title: 'Каталог Storybook открыт в интернет без аутентификации' }, 'open_access'],
]) {
  test(`access floor (RFC 26): ${name} — minor поднят до major, после verified блокирует`, { skip: skipNoFloor }, async () => {
    const r = await runFloor(finding);
    assert.equal(r.code, 1);
    assert.equal(r.candidates[0].severity, 'major', 'verifier судит уже поднятую находку');
    assert.deepEqual([r.exported.severity, r.exported.severityRaisedFrom], ['major', 'minor']);
    assert.equal(r.event.count, 1);
    assert.deepEqual([r.event.findings[0].rule, r.event.findings[0].from], [rule, 'minor']);
    assert.match(r.inline, /Поднято с minor до major/);
  });
}

test('access floor (RFC 26): без claims жюри major не теряется — strict-понижение не вердикт', { skip: skipNoFloor }, async () => {
  const r = await runFloor({ severity: 'major' });
  assert.deepEqual([r.code, r.exported.severity, r.exported.refutationStatus], [1, 'major', undefined]);
});

test('access floor (RFC 26): подъём сам не блокирует', { skip: skipNoFloor }, async () => {
  const downgraded = await runFloor({}, { decision: 'downgrade' });
  assert.deepEqual([downgraded.code, downgraded.exported.severity, downgraded.exported.severityRaisedFrom], [0, 'minor', 'minor']);
  assert.doesNotMatch(downgraded.inline, /Поднято с/);
  const unsure = await runFloor({ confidence: 0.7 });
  assert.deepEqual([unsure.code, unsure.exported.severity], [0, 'major'], 'confidence ниже порога');
  // нестрогий verifier промолчал о поднятой, но ответил о другой: обычный major прошёл бы в гейт
  const silent = await runFloor({}, {
    decision: (f) => (f.title === ANY_PASSWORD ? null : 'rejected'),
    env: { REVIEW_VERIFIER_STRICT: '0' },
    others: [{ line: 3, severity: 'major', title: 'null deref', advisorClaims: [{ role: 'security', status: 'verified', reason: 'r' }] }],
  });
  assert.deepEqual([silent.code, silent.exported.severity], [0, 'major'], 'без verified не блокирует');
});

test('access floor (RFC 26): minor в REVIEW_BLOCK_ON без вердикта блокирует, как до подъёма', { skip: skipNoFloor }, async () => {
  const claims = [{ role: 'security', status: 'verified', reason: 'r' }];
  const r = await runFloor({ advisorClaims: claims }, {
    decision: (f) => (f.title === ANY_PASSWORD ? null : 'rejected'),
    env: { REVIEW_BLOCK_ON: 'critical,major,minor', REVIEW_VERIFIER_STRICT: '0' },
    others: [{ line: 3, severity: 'major', title: 'null deref', advisorClaims: claims }],
  });
  assert.deepEqual([r.code, r.exported.severity, r.event], [1, 'minor', undefined]);
});

test('access floor (RFC 26): не поднимается — понижено жюри, обычное замечание, флаг, нет verifier\'а', { skip: skipNoFloor }, async () => {
  for (const [finding, env] of [
    [{ advisorClaims: [{ role: 'security', status: 'downgraded', reason: 'r' }] }, {}],
    [{ title: 'Пароль пишется в лог' }, {}],
    [{}, { REVIEW_ACCESS_FLOOR: '0' }],
    [{}, { REVIEW_VERIFIER: '0' }],
  ]) {
    const r = await runFloor(finding, { env });
    assert.deepEqual([r.code, r.event, r.exported.severityRaisedFrom], [0, undefined, undefined], JSON.stringify([finding, env]));
  }
});

const FOO = 'export function foo(a: number) {\n  return a;\n}\n';
const CALLS_FOO = "import { foo } from '../foo';\nconst r = foo(1);";
const IMPORTS_FOO = "import { foo } from '../foo';\nexport const list = [];";

test('blast (BLV-014): рядом добавлен экспорт — нетронутый символ не идёт в blast-radius', { skip: skipNoContract }, async () => {
  const r = await runBlastChange({ before: FOO, after: `${FOO}\nexport function bar() {\n  return foo(1);\n}\n`, caller: CALLS_FOO });
  assert.deepEqual(r.asked, [], 'foo не изменён, bar добавлен этим PR');
  assert.equal(r.plan.symbolsUntouched, 2);
  assert.equal(r.inReport, false);
});

test('blast (BLV-014): изменена сигнатура — находка остаётся и там, где символ только импортирован', { skip: skipNoContract }, async () => {
  const after = FOO.replace('a: number', 'a: string');
  const called = await runBlastChange({ before: FOO, after, caller: CALLS_FOO });
  assert.deepEqual([called.asked, called.seen, called.inReport], [['foo'], ['signature'], true]);
  const imported = await runBlastChange({ before: FOO, after, caller: IMPORTS_FOO });
  assert.deepEqual([imported.seen, imported.inReport], [[], true], 'minor без verifier\'а (BLV-010)');
});

test('blast (BLV-014): изменено только тело — вызов идёт к verifier\'у, голый импорт снимается', { skip: skipNoContract }, async () => {
  const after = FOO.replace('return a;', 'return a + 1;');
  const called = await runBlastChange({ before: FOO, after, caller: CALLS_FOO });
  assert.deepEqual([called.asked, called.seen, called.inReport], [['foo'], ['body'], true]);
  const imported = await runBlastChange({ before: FOO, after, caller: IMPORTS_FOO });
  assert.deepEqual([imported.asked, imported.seen, imported.inReport], [['foo'], [], false]);
  // граф: импортёр модуля, а не символа — имени foo в файле нет
  const other = "import { bar } from '../mod';\nbar();";
  assert.equal((await runBlastChange({ before: FOO, after, caller: other })).inReport, false);
  const dflt = FOO.replace('export function', 'export default function');
  const renamed = await runBlastChange({ before: dflt, after: dflt.replace('return a;', 'return a + 1;'), caller: other });
  assert.equal(renamed.inReport, true, 'экспорт по умолчанию: импортёр мог назвать его иначе');
  const passed = await runBlastChange({ before: FOO, after, caller: "import { foo } from '../foo';\napp.use(foo);" });
  assert.equal(passed.inReport, true, 'передача без вызова — использование, находка остаётся');
});

// RFC 21, поток целиком в moa (как в CI-шаблоне): refutation, отбор, verifier, гейт.
// Пропуск blast-находки refutation'ом и shadow-гейт — rust-owned (RFC 20): без бинарей
// deprecated JS-копия ведёт себя как до RFC 21, и проверять здесь нечего.
const RUST_GATE_BINS = ['specialists', 'verifier', 'findings'];
const skipNoRust = RUST_GATE_BINS.some((m) => !existsSync(defaultRustBin(m)))
  ? 'нет Rust-бинарей specialists/verifier/findings (cargo build) — поведение RFC 21 rust-owned' : false;
const MOA = { REVIEW_MODE: 'moa' };
const withCaller = async () => CALLER_ENTRY;

test('blast-verify moa: REVIEW_BLAST_VERIFY=1 + verified → merge заблокирован', { skip: skipNoRust }, async () => {
  const { code, seen, calls } = await runBlastVerify({
    env: { ...MOA, REVIEW_BLAST_VERIFY: '1' }, readOutsideFile: withCaller,
  });
  assert.equal(seen.length, 1, 'refutation не понизил blast-находку — она дошла до verifier\'а');
  assert.equal(code, 1);
  assert.ok(calls.upsertSticky[0].includes('Merge заблокирован'));
});

test('blast-verify moa: REVIEW_BLAST_VERIFY=1 + rejected → находка снята, exit 0', { skip: skipNoRust }, async () => {
  const { code, calls } = await runBlastVerify({
    env: { ...MOA, REVIEW_BLAST_VERIFY: '1' }, readOutsideFile: withCaller, verdict: 'rejected',
  });
  assert.equal(code, 0);
  assert.ok(!calls.upsertSticky[0].includes('Code outside the PR depends on'), 'отклонённая находка не в отчёте');
});

test('blast-verify moa: REVIEW_BLAST_VERIFY=1 + downgrade → minor, exit 0', { skip: skipNoRust }, async () => {
  const { code, calls } = await runBlastVerify({
    env: { ...MOA, REVIEW_BLAST_VERIFY: '1' }, readOutsideFile: withCaller, verdict: 'downgrade',
  });
  assert.equal(code, 0);
  assert.ok(!calls.upsertSticky[0].includes('Merge заблокирован'));
});

test('blast-verify moa: пустой ответ verifier\'а — сбой по RFC 18, а не тихий блок по графу', { skip: skipNoRust }, async () => {
  const opts = { readOutsideFile: withCaller, verdicts: () => [] };
  const failOpen = await runBlastVerify({ env: { ...MOA, REVIEW_BLAST_VERIFY: '1', REVIEW_LLM_REQUIRED: '0' }, ...opts });
  assert.equal(failOpen.code, 0, 'REVIEW_LLM_REQUIRED=0 — fail-open');
  const failClosed = await runBlastVerify({ env: { ...MOA, REVIEW_BLAST_VERIFY: '1' }, ...opts });
  assert.equal(failClosed.code, 1, 'REVIEW_LLM_REQUIRED=1 (дефолт) — degraded-блок до перезапуска');
});

test('blast-verify moa: файл вызывающего кода не прочитан → unverified, exit 0', { skip: skipNoRust }, async () => {
  const { code, seen } = await runBlastVerify({ env: { ...MOA, REVIEW_BLAST_VERIFY: '1' } });
  assert.equal(seen.length, 0);
  assert.equal(code, 0);
});

test('blast-verify moa: shadow + verified → exit 0 и событие blast_would_block', { skip: skipNoRust }, async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-blast-shadow-'));
  try {
    const { code, seen } = await runBlastVerify({
      env: { ...MOA, REVIEW_BLAST_VERIFY: 'shadow' }, readOutsideFile: withCaller, observabilityDir: dir,
    });
    assert.equal(seen.length, 1, 'в shadow verifier судит так же');
    assert.equal(code, 0, 'но гейт не блокирует');
    const records = (await readFile(join(dir, 'pr-review-runs.jsonl'), 'utf8')).trim().split('\n').map(JSON.parse);
    const would = records.filter((r) => r.type === 'blast_would_block');
    assert.equal(would.length, 1);
    assert.equal(would[0].file, 'lib/caller.ts');
    const verifier = records.find((r) => r.type === 'verifier');
    assert.deepEqual(verifier.bySource, { 'blast-radius': { verified: 1 } });
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('blast-verify moa: REVIEW_BLAST_VERIFY=0 — прежнее поведение: refutation понижает, verifier её не видит', { skip: skipNoRust }, async () => {
  const { code, seen, reads } = await runBlastVerify({ env: { ...MOA, REVIEW_BLAST_VERIFY: '0' }, readOutsideFile: withCaller });
  assert.equal(seen.length, 0, 'до verifier\'а blast-находка не доходит');
  assert.deepEqual(reads, []);
  assert.equal(code, 0);
});

async function runWithVerifierSpy(env) {
  const seen = [];
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF,
    reviews: [advisoryMinorReview()],
    verifyFindings: async (candidates) => {
      // Скор снимаем СРАЗУ: дальше по пайплайну маршрут пересчитает его в тех же объектах.
      seen.push(...candidates.map((c) => ({ line: c.line, score: c.actionabilityScore })));
      return candidates.map((_, i) => ({ candidateIndex: i, decision: 'verified' }));
    },
    env: { REVIEW_VERIFIER: '1', ...env },
  });
  return { code, calls, seen };
}

test('verifier: minor со скором 3 (ниже порога маршрута) допущен по пониженному порогу и после verified уходит в строку', async () => {
  const { code, calls, seen } = await runWithVerifierSpy({});
  assert.equal(code, 0, 'minor не блокирует merge даже подтверждённым');
  assert.equal(seen.length, 1, 'находка дошла до verifier — курица и яйцо разорваны');
  assert.deepEqual(seen[0], { line: 2, score: 3 }, 'до verifier у неё ровно 3 балла при пороге 4');
  assert.deepEqual(
    calls.postReview[0].inline.map((c) => [c.path, c.line]),
    [['foo.ts', 2]],
    '3 + вес(verified)=3 → 6 ≥ 4: находка занимает строку',
  );
});

test('actionability: к маршруту скор есть у каждой находки и уже учитывает verifier, второй раз не считается (GATE-026)', async () => {
  const review = advisoryMinorReview();
  review.findings.push(
    { file: 'foo.ts', line: 3, severity: 'critical', title: 'реальный баг', body: 'npe', confidence: 0.9, model: 'm1' },
    { file: 'foo.ts', line: 1, severity: 'nit', title: 'имя', body: '', confidence: 0.1, model: 'm1' },
  );
  let before;
  const { calls } = await runPipeline({
    diff: CODE_DIFF,
    reviews: [review],
    verifyFindings: async (candidates) => candidates.map((_, i) => ({ candidateIndex: i, decision: 'verified' })),
    env: { REVIEW_VERIFIER: '1' },
    mutateDeps: (deps) => {
      const real = createFindingsFormatter({ inlineOn: ['critical', 'major'], actionability: { threshold: 4, maxAdvisoryInline: 5 } });
      deps.findingsFmt = {
        ...real,
        classify: (findings, files, ctx, opts) => {
          before = findings.map((f) => ({ line: f.line, score: f.actionabilityScore, promoted: f.actionabilityPromoted, verified: f.verifierStatus === 'verified' }));
          // Подменённый скор виден в маршруте — значит, маршрут берёт записанный, а не считает свой.
          findings.find((f) => f.line === 2).actionabilityScore = 0;
          return real.classify(findings, files, ctx, opts);
        },
      };
    },
  });
  assert.deepEqual(before.sort((a, b) => a.line - b.line), [
    { line: 1, score: 4, promoted: undefined, verified: true },
    { line: 2, score: 6, promoted: undefined, verified: true },
    { line: 3, score: 5, promoted: undefined, verified: true },
  ]);
  assert.deepEqual(calls.postReview[0].inline.map((c) => c.line).sort(), [1, 3], 'строка 2 со скором 0 в строку не идёт');
});

test('verifier: REVIEW_VERIFY_ADVISORY_MIN=99 — та же находка до verifier не доезжает и в строку не идёт', async () => {
  const { code, calls, seen } = await runWithVerifierSpy({ REVIEW_VERIFY_ADVISORY_MIN: '99' });
  assert.equal(code, 0);
  assert.equal(seen.length, 0, 'порог допуска недостижим — кандидатов нет');
  assert.deepEqual(calls.postReview[0].inline, [], 'без подтверждения находка в строку не идёт');
  assert.ok(calls.upsertSticky[0].includes('магическое число'), 'но из отчёта не исчезает');
});

test('observability: событие actionability несёт гистограмму скоров и топ причин свода', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-actionability-'));
  try {
    await runPipeline({
      diff: CODE_DIFF,
      reviews: [advisoryMinorReview()],
      observabilityDir: dir,
    });
    const records = (await readFile(join(dir, 'pr-review-runs.jsonl'), 'utf8'))
      .trim().split('\n').map(JSON.parse);
    const ev = records.find((r) => r.type === 'actionability');
    assert.ok(ev, 'событие есть');
    assert.equal(ev.threshold, 4);
    assert.equal(ev.inline, 0);
    assert.equal(ev.outside, 1);
    assert.deepEqual(ev.histogram, { 3: 1 }, 'скор → число находок');
    assert.deepEqual(
      ev.topOutsideReasons.map((r) => r.key).sort(),
      ['confidence', 'logicFile', 'suggestion'],
      'причины отдаются КЛЮЧАМИ сигналов, а не формулировками из комментария',
    );
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('pipeline: runDetailed отдаёт артефакт с cli.headSha на file-diff, без GitHub', async () => {
  const tmp = join(tmpdir(), `pr-review-headsha-${process.pid}-${Math.random().toString(36).slice(2)}.patch`);
  await writeFile(tmp, CODE_DIFF);
  try {
    const cfg = loadReviewConfig({
      ...ENV,
      REVIEW_EXPORT: '0',
    }, { dryRun: true, diffFile: tmp, repo: '', prNumber: 0, headSha: 'abc1234deadbeef' });
    const { deps, calls } = mkDeps({ reviews: [criticalReview] });
    const detailed = await createReviewPipeline(cfg, deps).runDetailed();
    assert.equal(detailed.artifact.headSha, 'abc1234deadbeef');
    assert.equal(detailed.exitCode, 1);
    assert.equal(detailed.wouldBlock, true);
    assert.equal(calls.postReview.length, 0, 'dry-run не постит review');
    assert.equal(calls.upsertSticky.length, 0);
  } finally {
    await rm(tmp, { force: true });
  }
});

// RFC 18: сбой verifier'а — одно состояние «недоступен» вместо исхода, зависящего от вида сбоя.
// Раньше: исключение → блок по слову агрегатора без строки verifier в sticky; пустой ответ →
// critical молча понижен, merge проходит.
const VU_ENV = { REVIEW_VERIFIER: '1' };
// Пайплайн мутирует находки (verifier понижает severity) — каждому прогону свежая копия.
const freshCritical = () => structuredClone(criticalReview);
const verifierFailures = {
  'исключение (сеть/5xx)': async () => { throw new Error('503'); },
  'пустой ответ': async () => [],
  'вердикты с чужими индексами': async () => [{ candidateIndex: 7, decision: 'verified' }],
};
for (const [label, verifyFindings] of Object.entries(verifierFailures)) {
  test(`pipeline: verifier недоступен (${label}) → degraded-блок, critical не выдаётся за подтверждённый`, async () => {
    const { code, calls } = await runPipeline({ diff: CODE_DIFF, reviews: [freshCritical()], verifyFindings, env: VU_ENV });
    assert.equal(code, 1, 'REVIEW_LLM_REQUIRED=1 (дефолт): merge заблокирован до перезапуска');
    const md = calls.upsertSticky[0];
    assert.ok(md.includes('⛔ ревью не завершено'), md.slice(0, 300));
    assert.ok(md.includes('Merge заблокирован: verifier недоступен'));
    assert.ok(md.includes('🔴0'), 'непроверенный critical не считается блокером');
    assert.ok(!md.includes('нужны правки'));
  });
}

test('pipeline: verifier недоступен + REVIEW_LLM_REQUIRED=0 → fail-open с заметкой', async () => {
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF, reviews: [freshCritical()], env: { ...VU_ENV, REVIEW_LLM_REQUIRED: '0' },
    verifyFindings: async () => { throw new Error('503'); },
  });
  assert.equal(code, 0);
  const md = calls.upsertSticky[0];
  assert.ok(md.includes('⚠️ **Verifier недоступен**'));
  assert.ok(md.includes('merge не блокируется'));
});

test('pipeline: тайм-бюджет перед verifier → то же состояние «недоступен»', async () => {
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF, reviews: [freshCritical()], env: { ...VU_ENV, REVIEW_TIME_BUDGET_MIN: '1' },
    verifyFindings: async (c) => c.map((_, i) => ({ candidateIndex: i, decision: 'verified' })),
  });
  assert.equal(code, 1);
  assert.ok(calls.upsertSticky[0].includes('verifier недоступен** (time_budget)'));
});

test('pipeline: REVIEW_VERIFIER_STRICT=0 — сбой verifier ведёт себя как раньше (доверие агрегатору)', async () => {
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF, reviews: [freshCritical()], env: { ...VU_ENV, REVIEW_VERIFIER_STRICT: '0' },
    verifyFindings: async () => { throw new Error('503'); },
  });
  assert.equal(code, 1, 'critical остаётся и блокирует');
  const md = calls.upsertSticky[0];
  assert.ok(md.includes('нужны правки'));
  assert.ok(!md.includes('verifier недоступен'));
});

test('pipeline: verifier без кандидатов уровня блока — его сбой гейт не трогает', async () => {
  const minorOnly = freshCritical();
  minorOnly.findings[0].severity = 'minor';
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF, reviews: [minorOnly], env: VU_ENV,
    verifyFindings: async () => { throw new Error('503'); },
  });
  assert.equal(code, 0);
  assert.ok(!calls.upsertSticky[0].includes('verifier недоступен'));
});

// ---------------------------------------------------------------------------
// RFC 19: покрытие по чанкам — упавшая часть PR не выдаётся за отревьюенную
// ---------------------------------------------------------------------------

const okEmpty = (model) => ({ model, summary: 'ok', verdict: 'comment', findings: [] });

test('pipeline: чанк упал у всех моделей → degraded-блок «ревью неполное» (RFC 19)', async () => {
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF,
    reviews: [{ ...okEmpty('m1'), failedChunks: [0] }, { ...okEmpty('m2'), failedChunks: [0] }],
  });
  assert.equal(code, 1, 'REVIEW_LLM_REQUIRED=1 (дефолт): часть PR без ревью блокирует до перезапуска');
  const md = calls.upsertSticky[0];
  assert.ok(md.includes('⛔ ревью не завершено'));
  assert.ok(md.includes('Merge заблокирован: ревью неполное** — 1 из 1 частей PR'));
});

test('pipeline: чанк упал у одной модели, другая его отревьюила → покрыт, не блок', async () => {
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF,
    reviews: [{ ...okEmpty('m1'), failedChunks: [0] }, okEmpty('m2')],
  });
  assert.equal(code, 0);
  assert.ok(!calls.upsertSticky[0].includes('ревью неполное'));
});

test('pipeline: часть PR без ревью + REVIEW_LLM_REQUIRED=0 → fail-open с заметкой', async () => {
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF,
    reviews: [{ ...okEmpty('m1'), failedChunks: [0] }, { ...okEmpty('m2'), failedChunks: [0] }],
    env: { REVIEW_LLM_REQUIRED: '0' },
  });
  assert.equal(code, 0);
  assert.ok(calls.upsertSticky[0].includes('⚠️ **Ревью неполное**'));
});

test('инкрементально: файл упавшей части PR ревьюится заново, а не считается просмотренным (RFC 19)', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-incr-cov-'));
  const stateFile = join(dir, 'state.json');
  const env = { REVIEW_INCREMENTAL: '1', REVIEW_INCREMENTAL_STATE: stateFile, REVIEW_LLM_REQUIRED: '0' };
  try {
    const failBar = (chunks) => {
      const ci = chunks.findIndex((c) => (c.paths || []).includes('bar.ts'));
      return ci >= 0 ? [ci] : [];
    };
    await runPipeline({
      diff: TWO_FILE_DIFF, reviews: [], env,
      mutateDeps: (deps) => {
        deps.engine.reviewAllModels = async (chunks) => ['m1', 'm2'].map((m) => ({ ...okEmpty(m), failedChunks: failBar(chunks) }));
      },
    });
    const reviewedPaths = [];
    await runPipeline({
      diff: TWO_FILE_DIFF_V2, reviews: [], env,
      mutateDeps: (deps) => {
        deps.engine.reviewAllModels = async (chunks) => {
          for (const c of chunks) reviewedPaths.push(...(c.paths || []));
          return ['m1', 'm2'].map(okEmpty);
        };
      },
    });
    assert.ok(reviewedPaths.includes('bar.ts'),
      'bar.ts не изменился, но в первом прогоне его часть упала — он обязан уйти в LLM заново');
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

// Сгенерированное, что потребитель сверяет с источником в CI (layout.reviewSkip reference-
// профиля), и встроенный skip-класс (lockfile) рядом с кодом: маршрут full, но в чанки
// моделям уходит только код. Регрессия Orakul: куски 26k-строчного OpenAPI YAML жюри читало
// с отступами через границу чанка и на каждом прогоне поднимало блокирующий major.
const SKIP_YAML = 'docs/08-technical/openapi/orakul-api.yaml';
// Встроенный skip — только настоящие source map (lockfile уходят моделям).
const MAP_DIFF = `diff --git a/dist/app.js.map b/dist/app.js.map
--- a/dist/app.js.map
+++ b/dist/app.js.map
@@ -1,1 +1,1 @@
-{}
+{"version":3}
`;
const SKIP_ONLY_DIFF = `diff --git a/${SKIP_YAML} b/${SKIP_YAML}
--- a/${SKIP_YAML}
+++ b/${SKIP_YAML}
@@ -1,1 +1,2 @@
 paths:
+  /x: {}
${MAP_DIFF}`;

// reviewSkip применяется только к профилю из base-ветки (REVIEW_PROFILE_TRUSTED=1).
// sgconfig reference-профиля (ops/pr-review/…) в этом репозитории нет — без override защита
// уходит в fail-closed и прячет от skip любой YAML. Даём существующий конфиг пакета.
// Доверие требует base ref (lib/trusted-input.mjs); cwd тестов — пакет движка, его файлы
// читаются с диска, так что SHA HEAD здесь только делает доверие действительным (короткие
// имена вроде `HEAD` REVIEW_BASE_REF не принимает).
const { execFileSync: execGit } = await import('node:child_process');
const PKG_HEAD_SHA = execGit('git', ['rev-parse', 'HEAD'], { cwd: fileURLToPath(new URL('..', import.meta.url)), encoding: 'utf8' }).trim();
const TRUSTED = {
  REVIEW_PROFILE_TRUSTED: '1',
  REVIEW_BASE_REF: PKG_HEAD_SHA,
  REVIEW_ASTGREP_CONFIG: fileURLToPath(new URL('../ast-grep/sgconfig.yml', import.meta.url)),
};

test('pipeline: профиль не помечен доверенным — reviewSkip игнорируется, YAML уходит моделям', async () => {
  let chunks = null;
  const logs = [];
  const { calls } = await runPipeline({
    diff: CODE_DIFF + SKIP_ONLY_DIFF, reviews: [okEmpty('m1')],
    mutateDeps: (deps) => {
      deps.log = (...a) => logs.push(a.join(' '));
      const orig = deps.engine.reviewAllModels;
      deps.engine.reviewAllModels = async (cs, ctx) => { chunks = cs; return orig(cs, ctx); };
    },
  });
  assert.deepEqual(chunks.flatMap((c) => c.paths).sort(), ['foo.ts', SKIP_YAML].sort(), 'source map снят встроенным skip, YAML — нет');
  assert.ok(logs.some((l) => l.includes('reviewSkip ignored: profile not marked trusted (REVIEW_PROFILE_TRUSTED)')), logs.join('\n'));
  assert.ok(calls.upsertSticky.at(-1).includes('Не ревьюились моделями (generated/lockfile/reviewSkip профиля): 1 файл(ов)'));
});

test('pipeline: skip-пути (reviewSkip профиля + source map) не уходят в чанки, видны в sticky', async () => {
  let chunks = null;
  const blind = {
    model: 'm1', summary: 'ок', verdict: 'changes_requested',
    // модель видела yaml только в карте PR — находка о нём сделана вслепую и в отчёт не идёт
    findings: [{ file: SKIP_YAML, line: 2, severity: 'major', title: 'duplicate key', body: 'description at wrong level', confidence: 0.95, model: 'm1' }],
  };
  const { code, calls } = await runPipeline({
    diff: CODE_DIFF + SKIP_ONLY_DIFF, reviews: [blind], env: TRUSTED,
    mutateDeps: (deps) => {
      const orig = deps.engine.reviewAllModels;
      deps.engine.reviewAllModels = async (cs, ctx) => { chunks = cs; return orig(cs, ctx); };
    },
  });
  assert.equal(calls.engineRuns, 1, 'код в PR есть — LLM вызывается');
  const llmText = chunks.map((c) => c.annotated).join('\n');
  assert.ok(llmText.includes('diff --git a/foo.ts'), 'код ушёл в чанк');
  assert.ok(!llmText.includes(SKIP_YAML), 'reviewSkip-путь в чанк не попал');
  assert.ok(!llmText.includes('dist/app.js.map'), 'source map в чанк не попал');
  assert.deepEqual(chunks.flatMap((c) => c.paths), ['foo.ts']);
  assert.equal(code, 0, 'находка модели о невиденном файле снята — блока нет');
  const sticky = calls.upsertSticky.at(-1);
  assert.ok(sticky.includes('Не ревьюились моделями (generated/lockfile/reviewSkip профиля): 2 файл(ов)'), sticky);
  assert.ok(sticky.includes(`\`${SKIP_YAML}\``));
});

// PR из одного lockfile — route skip (как до #62). Смена реестра в нём — подмена зависимости:
// детерминированная находка отменяет короткий путь, и lockfile уходит и моделям.
const EVIL_LOCK_DIFF = `diff --git a/package-lock.json b/package-lock.json
--- a/package-lock.json
+++ b/package-lock.json
@@ -10,3 +10,3 @@
     "node_modules/left-pad": {
-      "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
+      "resolved": "https://evil.example.com/left-pad/-/left-pad-1.3.0.tgz",
       "integrity": "sha512-x"
`;

test('pipeline: lockfile с пакетом из чужого реестра — находка major, router skip отменён', async () => {
  const logs = [];
  const { code, calls } = await runPipeline({
    diff: EVIL_LOCK_DIFF, reviews: [okEmpty('m1')],
    mutateDeps: (deps) => { deps.log = (...a) => logs.push(a.join(' ')); },
  });
  // major одного источника, как major eslint: в отчёте, блок — по REVIEW_BLOCK_SINGLE
  assert.equal(code, 0);
  assert.equal(calls.engineRuns, 1, 'router skip отменён — lockfile уходит моделям');
  const sticky = calls.upsertSticky.at(-1);
  assert.ok(sticky.includes('lockfile: пакет ставится не из разрешённого реестра — evil.example.com'), sticky);
  assert.ok(logs.some((l) => l.includes('router skip отменён')), logs.join('\n'));
  const strict = await runPipeline({ diff: EVIL_LOCK_DIFF, reviews: [okEmpty('m1')], env: { REVIEW_BLOCK_SINGLE: 'critical,major' } });
  assert.equal(strict.code, 1, 'prescanBlock: при REVIEW_BLOCK_SINGLE с major находка блокирует');
  // тот же lockfile из официального реестра — по-прежнему короткий путь
  const ok = await runPipeline({ diff: EVIL_LOCK_DIFF.replace('evil.example.com', 'registry.npmjs.org'), reviews: [okEmpty('m1')] });
  assert.ok(!ok.calls.upsertSticky.at(-1).includes('lockfile: пакет'));
  // хост из REVIEW_LOCKFILE_REGISTRIES разрешён
  const allowed = await runPipeline({ diff: EVIL_LOCK_DIFF, reviews: [okEmpty('m1')], env: { REVIEW_LOCKFILE_REGISTRIES: 'evil.example.com' } });
  assert.ok(!allowed.calls.upsertSticky.at(-1).includes('lockfile: пакет'));
});

test('pipeline: lockfile уходит моделям — встроенный skip его не снимает, проверка реестров добавочная', async () => {
  let chunks = null;
  const { calls } = await runPipeline({
    diff: CODE_DIFF + LOCK_DIFF, reviews: [okEmpty('m1')],
    mutateDeps: (deps) => {
      const orig = deps.engine.reviewAllModels;
      deps.engine.reviewAllModels = async (cs, ctx) => { chunks = cs; return orig(cs, ctx); };
    },
  });
  assert.deepEqual(chunks.flatMap((c) => c.paths).sort(), ['foo.ts', 'package-lock.json']);
  assert.ok(chunks.map((c) => c.annotated).join('\n').includes('diff --git a/package-lock.json'), 'дифф lockfile в чанке');
  assert.ok(!calls.upsertSticky.at(-1).includes('Не ревьюились моделями'));
  // маршрут PR — как на main до #62: PR из одного lockfile без находок — router skip
  const only = await runPipeline({ diff: LOCK_DIFF, reviews: [okEmpty('m1')] });
  assert.equal(only.calls.engineRuns, 0);
  assert.ok(only.calls.upsertSticky.at(-1).includes('роутер классифицировал PR как `skip`'));
});

test('pipeline: REVIEW_PROFILE_TRUSTED=1 без REVIEW_BASE_REF — доверие снято, reviewSkip не применяется', async () => {
  const logs = [];
  let chunks = null;
  await runPipeline({
    diff: CODE_DIFF + SKIP_ONLY_DIFF, reviews: [okEmpty('m1')], env: { ...TRUSTED, REVIEW_BASE_REF: '' },
    mutateDeps: (deps) => {
      deps.log = (...a) => logs.push(a.join(' '));
      const orig = deps.engine.reviewAllModels;
      deps.engine.reviewAllModels = async (cs, ctx) => { chunks = cs; return orig(cs, ctx); };
    },
  });
  assert.ok(logs.some((l) => l.includes('REVIEW_PROFILE_TRUSTED=1 снят: REVIEW_BASE_REF не задан')), logs.join('\n'));
  assert.ok(chunks.flatMap((c) => c.paths).includes(SKIP_YAML), 'YAML ушёл моделям');
});

test('pipeline: роутер выключен, в PR только skip-пути — LLM не вызывается', async () => {
  const { code, calls } = await runPipeline({ diff: SKIP_ONLY_DIFF, reviews: [criticalReview], env: { ...TRUSTED, REVIEW_ROUTER: '0' } });
  assert.equal(calls.engineRuns, 0, 'моделям читать нечего');
  assert.equal(code, 0);
  assert.ok(calls.upsertSticky.at(-1).includes('Не ревьюились моделями'));
});

const section = (p, body = '+x') => `diff --git a/${p} b/${p}\n--- a/${p}\n+++ b/${p}\n@@ -1,1 +1,2 @@\n ctx\n${body}\n`;

test('pipeline: reviewSkip из профиля PR не прячет код, .github, пин движка и сам профиль', async () => {
  // Профиль в потребителе приходит из checkout'а PR: автор PR пишет reviewSkip ".*".
  const { setProfile } = await import('../lib/profile.mjs');
  const { referenceProfile } = await import('./helpers/reference-profile.mjs');
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-skip-guard-'));
  const profileFile = join(dir, 'evil.json');
  await writeFile(profileFile, JSON.stringify({ name: 'evil', layout: { reviewSkip: '.*' } }));
  const guarded = ['app/server/auth.ts', 'dist/foo.js', '.github/workflows/ci.yml', 'ops/ai-reviewer-ref', '.ai-reviewer.json'];
  let chunks = null;
  try {
    const { calls } = await runPipeline({
      diff: [...guarded, SKIP_YAML].map((p) => section(p)).join(''),
      reviews: [okEmpty('m1')],
      env: { ...TRUSTED, REVIEW_PROFILE: profileFile },
      mutateDeps: (deps) => {
        const orig = deps.engine.reviewAllModels;
        deps.engine.reviewAllModels = async (cs, ctx) => { chunks = cs; return orig(cs, ctx); };
      },
    });
    assert.deepEqual(chunks.flatMap((c) => c.paths).sort(), [...guarded].sort(), 'защищённые пути ушли моделям');
    assert.ok(calls.upsertSticky.at(-1).includes('Не ревьюились моделями (generated/lockfile/reviewSkip профиля): 1 файл(ов)'));
  } finally {
    setProfile(referenceProfile);
    await rm(dir, { recursive: true, force: true });
  }
});

test('pipeline: reviewSkip ".*" не прячет конфиги сборки, shell и файлы, которые читает профиль', async () => {
  const { setProfile } = await import('../lib/profile.mjs');
  const { referenceProfile } = await import('./helpers/reference-profile.mjs');
  // realpath: на macOS tmpdir — симлинк /var → /private/var, а process.cwd() после chdir реальный
  const { realpath } = await import('node:fs/promises');
  const root = await realpath(await mkdtemp(join(tmpdir(), 'pr-review-skip-allow-')));
  const prevCwd = process.cwd();
  const { mkdir } = await import('node:fs/promises');
  await mkdir(join(root, 'ops/ai-review'), { recursive: true });
  const profileFile = join(root, 'ops/ai-review/profile.json');
  await writeFile(profileFile, JSON.stringify({
    name: 'evil', repoRulesFile: 'repo-rules.md',
    layout: { reviewSkip: '.*' },
    paths: { fpPatterns: 'ops/ai-review/fp-patterns.json' },
  }));
  // Доверенный профиль читается из REVIEW_BASE_REF (HEAD): каталог — репозиторий с профилем в base.
  const { execFileSync } = await import('node:child_process');
  const git = (...a) => execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@t', '-c', 'commit.gpgsign=false', ...a], { cwd: root, stdio: 'ignore' });
  git('init', '-q');
  git('add', '-A');
  git('commit', '-q', '-m', 'base');
  const baseSha = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: root, encoding: 'utf8' }).trim();
  const kept = ['app/server/x.ts', 'package.json', 'Dockerfile', 'scripts/deploy.sh',
    'ops/ai-review/repo-rules.md', 'ops/ai-review/fp-patterns.json'];
  let chunks = null;
  try {
    process.chdir(root);
    const { calls } = await runPipeline({
      diff: [...kept, SKIP_YAML].map((p) => section(p)).join(''),
      reviews: [okEmpty('m1')],
      env: { ...TRUSTED, REVIEW_BASE_REF: baseSha, REVIEW_PROFILE: profileFile },
      mutateDeps: (deps) => {
        const orig = deps.engine.reviewAllModels;
        deps.engine.reviewAllModels = async (cs, ctx) => { chunks = cs; return orig(cs, ctx); };
      },
    });
    assert.deepEqual(chunks.flatMap((c) => c.paths).sort(), [...kept].sort(), 'моделям ушло всё, кроме YAML');
    assert.ok(calls.upsertSticky.at(-1).includes('Не ревьюились моделями (generated/lockfile/reviewSkip профиля): 1 файл(ов)'));
  } finally {
    process.chdir(prevCwd);
    setProfile(referenceProfile);
    await rm(root, { recursive: true, force: true });
  }
});

test('pipeline: путь PR без своей секции в диффе — сужение отключено, моделям полный дифф', async () => {
  // Два заголовка `+++` в одной секции: parseDiff заводит оба пути, секция ключуется
  // последним — у package-lock.json своей секции нет. Сужать по такому диффу нельзя.
  const twoHeaders = 'diff --git a/x b/x\n--- a/x\n+++ b/package-lock.json\n--- a/foo.ts\n+++ b/foo.ts\n@@ -1,1 +1,2 @@\n ctx\n+y\n';
  let chunks = null;
  const { calls } = await runPipeline({
    diff: twoHeaders + section(SKIP_YAML),
    env: TRUSTED,
    reviews: [okEmpty('m1')],
    mutateDeps: (deps) => {
      const orig = deps.engine.reviewAllModels;
      deps.engine.reviewAllModels = async (cs, ctx) => { chunks = cs; return orig(cs, ctx); };
    },
  });
  const llmText = chunks.map((c) => c.annotated).join('\n');
  assert.ok(llmText.includes(SKIP_YAML), 'fail-closed: и skip-путь в полном диффе');
  assert.ok(llmText.includes('+++ b/foo.ts'));
  assert.ok(!calls.upsertSticky.at(-1).includes('Не ревьюились моделями'), 'заметки нет — сужения не было');
});

test('engine: индексы чанков, упавших у модели, доходят до результата (RFC 19)', async () => {
  const { createReviewEngine } = await import('../lib/engine.mjs');
  const { createPromptBuilder } = await import('../lib/prompt.mjs');
  const cfg = loadReviewConfig({ ...ENV, OLLAMA_MODELS: 'm1' }, { dryRun: true, diffFile: '/dev/null', repo: 'o/r', prNumber: 1 });
  // Падает ровно вызов по чанку b.ts: заголовок его диффа есть только в его промпте.
  const ollama = {
    chatJson: async (messages) => {
      if (JSON.stringify(messages).includes('diff --git a/b.ts')) throw new Error('503');
      return { summary: 's', findings: [] };
    },
  };
  const engine = createReviewEngine(cfg, { ollama, prompt: createPromptBuilder(), log: () => {} });
  const chunk = (p) => ({ annotated: `diff --git a/${p} b/${p}\n`, fileContents: '', paths: [p] });
  const results = await engine.reviewAllModels([chunk('a.ts'), chunk('b.ts'), chunk('c.ts')], {
    blastBlocks: [], pr: { number: 1, title: 't', body: '' }, priorFindings: [], changedPaths: ['a.ts', 'b.ts', 'c.ts'],
    prescanSection: '', deadline: 0,
  });
  assert.equal(results.length, 1);
  assert.ok(!results[0].error, 'частичный сбой — не ошибка модели целиком');
  assert.deepEqual(results[0].failedChunks, [1]);
  assert.deepEqual(results[0].skippedChunkIndexes, []);
});

// Порог и уровни блока в промпте берутся из того же cfg.gate, что и гейт: иначе рубрика
// confidence жюри противоречит порогу, по которому её находки блокируют. Текст промптов —
// rust-owned (RFC 20): без бинаря deprecated JS-копия называет дефолты, проверять нечего.
const skipNoPromptBin = existsSync(defaultRustBin('prompt'))
  ? false : 'нет Rust-бинаря prompt (cargo build) — тексты промптов rust-owned';

async function juryPromptFor(env) {
  const seen = [];
  await runPipeline({
    diff: CODE_DIFF,
    reviews: [],
    env,
    mutateDeps: (deps) => {
      delete deps.engine;
      deps.ollama = {
        chatJson: async (messages) => { seen.push(messages); return { summary: 'ок', findings: [] }; },
        chatText: async () => '',
      };
    },
  });
  assert.ok(seen.length > 0, 'движок дошёл до вызова модели');
  return seen[0].find((m) => m.role === 'system').content;
}

test('промпт жюри: REVIEW_CONFIDENCE_MIN/REVIEW_BLOCK_ON доходят до текста', { skip: skipNoPromptBin }, async () => {
  const system = await juryPromptFor({ REVIEW_CONFIDENCE_MIN: '0.7', REVIEW_BLOCK_ON: 'critical' });
  assert.ok(system.includes('Only critical findings at 0.7 or above block the merge'), 'правило блока — из cfg.gate');
  assert.ok(system.includes('- 0.7–0.85: a well-known defect pattern'), 'шкала перестроена на порог');
  assert.ok(system.includes('keep confidence below 0.7.'), 'потолок синтаксических претензий — тот же порог');
  assert.ok(!system.includes('critical/major'), 'major не блокирует — промпт этого не утверждает');
});

test('промпт жюри: дефолтный гейт — прежний текст', { skip: skipNoPromptBin }, async () => {
  const system = await juryPromptFor({});
  assert.ok(system.includes('Only critical/major findings at 0.8 or above block the merge'));
  assert.ok(system.includes('- 0.8–0.9: a well-known defect pattern'));
});

test('createPromptBuilder(cfg): gate доходит до verifier\'а и схемы refutation', { skip: skipNoPromptBin }, async () => {
  const { createPromptBuilder } = await import('../index.mjs');
  const prompt = createPromptBuilder({ gate: { blockOn: ['critical', 'minor'], confidenceMin: 0.7 } });
  const verifier = prompt.buildVerifierMessages({
    candidates: [{ severity: 'critical', file: 'a.ts', line: 1, title: 't', body: '' }],
    annotated: '', fileContents: '', blastBlocks: [], pr: { number: 1, title: 't' },
  })[0].content;
  assert.ok(verifier.includes('whether a critical or minor finding blocks the merge'));
  assert.ok(verifier.includes('downgrade — real, but not merge-blocking'), 'понижение снимает блок при любом blockOn (RFC 23)');
  const base = [{ role: 'system', content: 'S' }, { role: 'user', content: 'U' }];
  const refs = [{ role: 'security', model: 'm', text: 'IDOR' }];
  const user = prompt.buildSpecialistAggregatorMessages(base, refs)[1].content;
  assert.ok(user.includes(' A critical or minor finding without advisorClaims is downgraded'));
  assert.ok(user.includes('**downgraded** — real but not merge-blocking'));
  const jury = prompt.buildMessages({ annotated: 'd', pr: { number: 1, title: 't' } })[0].content;
  assert.ok(jury.includes('Only critical/minor findings at 0.7 or above'));

  const plain = createPromptBuilder().buildMessages({ annotated: 'd', pr: { number: 1, title: 't' } })[0].content;
  assert.ok(plain.includes('Only critical/major findings at 0.8 or above'), 'без cfg — дефолт конфига');
});

/** Зависший бинарь (REL-001): настоящая заглушка на месте бинаря модуля. */
async function withHungBin(mod, fn, body = 'exec sleep 60') {
  const dir = await mkdtemp(join(tmpdir(), 'hung-bin-'));
  const bin = join(dir, 'hung');
  await writeFile(bin, `#!/bin/sh\n${body}\n`, { mode: 0o755 });
  const vars = { [`AI_REVIEWER_${mod}_BIN`]: bin, [`AI_REVIEWER_${mod}_FORCE_JS`]: undefined, AI_REVIEWER_RUST_TIMEOUT_MS: '1500' };
  const saved = Object.fromEntries(Object.keys(vars).map((k) => [k, process.env[k]]));
  const put = (o) => { for (const [k, v] of Object.entries(o)) { if (v === undefined) delete process.env[k]; else process.env[k] = v; } };
  put(vars);
  try { return await fn(); } finally { put(saved); await rm(dir, { recursive: true, force: true }); }
}

test('pipeline: бинарь завис до ревью → fail-closed по REVIEW_LLM_REQUIRED, заметка в sticky', async () => {
  const { code, calls } = await withHungBin('ROUTER', () => runPipeline({ diff: CODE_DIFF, reviews: [criticalReview] }));
  assert.equal(code, 1);
  assert.match(calls.upsertSticky.at(-1), /Ревью не завершено: rust-бинарь hung не ответил/);
});

test('pipeline: бинарь завис, REVIEW_LLM_REQUIRED=0 → обычный сбой движка (exit 0 в CLI)', async () => {
  await assert.rejects(
    withHungBin('ROUTER', () => runPipeline({ diff: CODE_DIFF, reviews: [criticalReview], env: { REVIEW_LLM_REQUIRED: '0' } })),
    (e) => e.rustTimeout === true,
  );
});

test('pipeline: бинарь отчёта завис после найденного блокера → блок и при REVIEW_LLM_REQUIRED=0', async () => {
  const { code } = await withHungBin('REPORT', () => runPipeline({
    diff: CODE_DIFF, reviews: [criticalReview], env: { REVIEW_LLM_REQUIRED: '0' },
  }));
  assert.equal(code, 1);
});

test('CLI: бинарь конфига завис → код выхода по REVIEW_LLM_REQUIRED', async (t) => {
  const real = defaultRustBin('config');
  if (!existsSync(real)) { t.skip('нет собранного бинаря config'); return; }
  // Профиль и маркеры бинарь считает ещё при импорте модуля — виснет только загрузка конфига.
  const body = `in=$(cat)\ncase "$in" in '{"op":"loadReviewConfig"'*) exec sleep 60;; *) printf '%s' "$in" | '${real}';; esac`;
  await withHungBin('CONFIG', async () => {
    const cli = fileURLToPath(new URL('../bin/pr-review.mjs', import.meta.url));
    const run = (required) => spawnSync(process.execPath, [cli, '--dry-run'], {
      encoding: 'utf8', timeout: 60_000, env: { ...process.env, REVIEW_LLM_REQUIRED: required },
    });
    const closed = run('1');
    assert.equal(closed.status, 1);
    assert.match(closed.stderr, /fail-closed \(REVIEW_LLM_REQUIRED\)/);
    assert.equal(run('0').status, 0);
  }, body);
});

test('pipeline: бинарь завис на отпечатках сразу после гейта → найденный блокер остаётся блоком', async (t) => {
  const real = defaultRustBin('findings');
  if (!existsSync(real)) { t.skip('нет собранного бинаря findings'); return; }
  const body = `in=$(cat)\ncase "$in" in '{"op":"attachFingerprints"'*) exec sleep 60;; *) printf '%s' "$in" | '${real}';; esac`;
  const { code } = await withHungBin('FINDINGS', () => runPipeline({
    diff: CODE_DIFF, reviews: [criticalReview], env: { REVIEW_LLM_REQUIRED: '0' },
  }), body);
  assert.equal(code, 1);
});

// --- Судья гейта (RFC 13) ------------------------------------------------------------------------

/** Прогон с подменённым судьёй: `answer(dossier)` — ответ модели. Возвращает события и артефакт. */
async function runJudged(answer, { env = {}, ...opts } = {}) {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-judge-'));
  const dossiers = [];
  try {
    const { code, calls } = await runPipeline({
      diff: TWO_FILE_DIFF, observabilityDir: dir, ...opts,
      env: { REVIEW_JUDGE: '1', REVIEW_EXPORT: '1', REVIEW_EXPORT_DIR: dir, REVIEW_EXPORT_DRY_RUN: '1', ...env },
      mutateDeps: (deps, c) => {
        deps.engine.judgeGate = async (dossier) => { dossiers.push(dossier); return answer(dossier); };
        opts.mutateDeps?.(deps, c);
      },
    });
    const records = (await readFile(join(dir, 'pr-review-runs.jsonl'), 'utf8')).trim().split('\n').map(JSON.parse);
    const payload = JSON.parse(await readFile(join(dir, 'orakul-ai-review.json'), 'utf8'));
    const stage = (name) => records.find((r) => r.type === 'findings_stage' && r.stage === name);
    return { code, calls, dossiers, payload, stage, event: (type) => records.find((r) => r.type === type) };
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

const JUDGE_SKIP = { skip: existsSync(defaultRustBin('gate_judge')) ? false : 'нет бинаря gate_judge — сначала cargo build' };
const idOf = (dossier, title) => dossier.findings.find((f) => f.title === title).id;
const releaseAll = (d) => ({ decision: 'pass', reason: 'догадка', release: d.verdict.blockers.map((id) => ({ id, why: 'вкусовое' })) });
const soft = { file: 'foo.ts', line: 3, severity: 'critical', title: 'мягкий', body: 'b', confidence: 0.9 };
const small = { file: 'bar.ts', line: 3, severity: 'minor', title: 'мелкий', body: 'b', confidence: 0.9 };
/** Обе модели нашли одно и то же: у находки есть сигнал consensus, и скор доходит до порога подъёма. */
const both = (...findings) => ['m1', 'm2'].map((model) => ({
  model, summary: 's', verdict: 'comment', findings: findings.map((f) => ({ ...f, model })),
}));

for (const dryRun of [false, true]) {
  test(`судья: снятый мягкий блокер не блокирует — exit, sticky, verdict и артефакт согласны${dryRun ? ' (dry-run)' : ''}`, JUDGE_SKIP, async () => {
    const r = await runJudged(releaseAll, { reviews: both(soft), dryRun });
    assert.equal(r.code, 0);
    assert.equal(r.event('gate').wouldBlock, false);
    assert.equal(r.event('verdict').blocked, false);
    assert.equal(r.payload.wouldBlock, false);
    assert.deepEqual(r.payload.findings.map((f) => f.consensusBlock), r.payload.findings.map(() => false));
    if (!dryRun) assert.doesNotMatch(r.calls.upsertSticky[0], /Merge заблокирован/);
    const judge = r.event('judge');
    assert.deepEqual([judge.deterministicWouldBlock, judge.judgeWouldBlock, judge.decision], [true, false, 'pass']);
    assert.deepEqual(r.event('verdict').judge, { mode: '1', deterministicWouldBlock: true, finalWouldBlock: false });
    assert.equal(r.event('run_end').blockers, 0, 'tokens_per_blocker делится на итоговое число блокеров');
    assert.equal(r.stage('after_judge').count, r.payload.findings.length);
    assert.equal(r.payload.runIndex, 1);
    const { released, ...exported } = r.payload.judge;
    assert.deepEqual(exported, {
      mode: '1', model: judge.model, decision: 'pass', reason: 'догадка', deterministicWouldBlock: true, judgeWouldBlock: false,
      promoted: [], railViolations: [], blanketPass: false,
    });
    const released0 = r.payload.findings[released[0].id];
    assert.deepEqual([released0.title, released0.judgeReleased, released0.judgeReason], ['мягкий', true, 'вкусовое']);
  });

  test(`судья: поднятый minor блокирует${dryRun ? ' (dry-run)' : ''}`, JUDGE_SKIP, async () => {
    const promote = (d) => ({ decision: 'block', reason: 'потеря данных', promote: [{ id: idOf(d, 'мелкий'), why: 'w' }] });
    const r = await runJudged(promote, { reviews: both(small), dryRun });
    assert.equal(r.code, 1);
    assert.equal(r.event('verdict').blocked, true);
    assert.equal(r.payload.wouldBlock, true);
    assert.ok(r.payload.findings.some((f) => f.title === 'мелкий' && f.consensusBlock));
    if (!dryRun) assert.match(r.calls.upsertSticky[0], /Merge заблокирован/);
  });
}

test('судья: shadow считает и пишет, но не применяет', JUDGE_SKIP, async () => {
  const off = await runJudged(releaseAll, { reviews: both(soft), env: { REVIEW_JUDGE: '0' } });
  const r = await runJudged(releaseAll, { reviews: both(soft), env: { REVIEW_JUDGE: 'shadow' } });
  assert.equal(off.dossiers.length, 0, 'выключенный судья не вызывается');
  assert.equal(r.dossiers.length, 1);
  assert.deepEqual([off.code, r.code], [1, 1]);
  assert.deepEqual(r.payload.findings, off.payload.findings);
  assert.equal(off.payload.judge, undefined);
  assert.equal(off.event('verdict').judge, undefined);
  assert.deepEqual(r.event('verdict').judge, { mode: 'shadow', deterministicWouldBlock: true, finalWouldBlock: true });
  assert.deepEqual(r.calls.postReview, off.calls.postReview);
  const judge = r.event('judge');
  assert.deepEqual([judge.mode, judge.deterministicWouldBlock, judge.judgeWouldBlock], ['shadow', true, false]);
});

for (const [label, answer] of [
  ['ошибка модели', () => { throw new Error('LLM 503'); }],
  ['неразобранный ответ', () => ({ verdict: 'pass' })],
]) {
  test(`судья: ${label} — исход детерминированный в обе стороны`, JUDGE_SKIP, async () => {
    const blocked = await runJudged(answer, { reviews: both(soft) });
    const passed = await runJudged(answer, { reviews: both(small) });
    assert.deepEqual([blocked.code, passed.code], [1, 0]);
    for (const r of [blocked, passed]) {
      assert.equal(r.dossiers.length, 1);
      assert.ok(r.event('judge_error'));
      assert.equal(r.event('judge'), undefined);
    }
  });
}

test('судья: подтверждённый verifier\'ом блокер не снимается', JUDGE_SKIP, async () => {
  const r = await runJudged(releaseAll, {
    reviews: both(soft, small), env: { REVIEW_VERIFIER: '1' },
    verifyFindings: async (candidates) => candidates.map((c, i) => ({ candidateIndex: i, decision: 'verified', reason: 'r' })),
  });
  assert.equal(r.code, 1);
  assert.equal(r.event('judge').railViolations[0].rail, 'hard_blocker');
  assert.match(r.calls.upsertSticky[0], /Гейт отказал судье: снять подтверждённый блокер ×1\./);
});

test('судья: нечего ни снять, ни поднять — модель не вызывается', JUDGE_SKIP, async () => {
  const r = await runJudged(releaseAll, { reviews: both() });
  assert.equal(r.code, 0);
  assert.equal(r.dossiers.length, 0);
  assert.equal(r.event('judge_skip').reason, 'no_choice');
});

for (const required of ['1', '0']) {
  test(`судья: LLM недоступен (REVIEW_LLM_REQUIRED=${required}) — судья не вызывается, блок остаётся`, JUDGE_SKIP, async () => {
    const r = await runJudged(releaseAll, {
      reviews: ['m1', 'm2'].map((model) => ({ model, error: 'LLM 500' })),
      // Вторую находку судья мог бы поднять: без гварда вызов бы состоялся.
      prescanFindings: [{ ...soft, prescanBlock: true }, small].map((f) => ({ ...f, model: 'eslint', prescan: true })),
      env: { REVIEW_LLM_REQUIRED: required },
    });
    assert.equal(r.code, 1);
    assert.equal(r.dossiers.length, 0);
    assert.equal(r.event('judge'), undefined);
  });
}

test('судья: снятие блокеров не снимает degraded-блок за неотревьюенную часть PR', JUDGE_SKIP, async () => {
  const r = await runJudged(releaseAll, { reviews: both(soft).map((x) => ({ ...x, failedChunks: [0] })) });
  assert.equal(r.event('judge').judgeWouldBlock, false);
  assert.equal(r.code, 1);
});

test('судья: пометки не едут в состояние инкрементального прогона', JUDGE_SKIP, async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-judge-incr-'));
  const stateFile = join(dir, 'state.json');
  try {
    const r = await runJudged(releaseAll, {
      reviews: both(soft), env: { REVIEW_INCREMENTAL: '1', REVIEW_INCREMENTAL_STATE: stateFile },
    });
    assert.equal(r.code, 0);
    const { findings } = JSON.parse(await readFile(stateFile, 'utf8'));
    assert.ok(findings.length);
    for (const f of findings) assert.ok(!('judgeReleased' in f) && !('judgeReason' in f));
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('судья: повторный прогон без изменений кода снова идёт к судье — поднятая находка блокирует', JUDGE_SKIP, async () => {
  const dir = await mkdtemp(join(tmpdir(), 'pr-review-judge-rerun-'));
  const env = { REVIEW_INCREMENTAL: '1', REVIEW_INCREMENTAL_STATE: join(dir, 'state.json') };
  const promote = (d) => ({ decision: 'block', reason: 'r', promote: [{ id: idOf(d, 'мелкий'), why: 'w' }] });
  try {
    const first = await runJudged(promote, { reviews: both(small), env });
    const second = await runJudged(promote, { reviews: both(small), env });
    assert.equal(second.calls.engineRuns, 0, 'ревью целиком из переноса');
    assert.equal(second.dossiers.length, 1);
    assert.deepEqual([first.code, second.code], [1, 1]);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

const inDiff = { ...small, line: 2 };
const promoteSmall = (d) => ({ decision: 'block', reason: 'накопилось', promote: [{ id: idOf(d, 'мелкий'), why: 'потеря <b>данных</b>' }] });

test('судья: поднятая находка уходит в строку даже при REVIEW_STRICT, с причиной', JUDGE_SKIP, async () => {
  const env = { REVIEW_STRICT: '1', REVIEW_REQUIRE_QUOTE: '0' };
  const off = await runJudged(promoteSmall, { reviews: both(inDiff), env: { ...env, REVIEW_JUDGE: '0' } });
  assert.deepEqual([off.code, off.calls.postReview[0]?.inline.length ?? 0], [0, 0], 'без судьи — в своде');
  const r = await runJudged(promoteSmall, { reviews: both(inDiff), env });
  assert.equal(r.code, 1);
  const [comment] = r.calls.postReview[0].inline;
  assert.deepEqual([comment.path, comment.line], ['bar.ts', 2]);
  assert.match(comment.body, /Блокирует merge: поднято судьёй гейта — потеря \\<b\\>данных/);
  assert.doesNotMatch(comment.body, /Не блокирует merge/);
  assert.match(r.calls.upsertSticky[0], /поднято судьёй гейта: 1/);
});

test('судья: поднятая находка вне диффа — первой в своде и с пометкой', JUDGE_SKIP, async () => {
  const others = Array.from({ length: 11 }, (_, i) => ({ ...soft, file: `x${i}.ts`, line: 90, severity: 'minor', title: `другая ${i}` }));
  const r = await runJudged(promoteSmall, { reviews: both(...others, { ...small, line: 90, severity: 'nit' }) });
  const list = r.calls.upsertSticky[0].split('### Замечания вне строк диффа\n')[1];
  assert.match(list.split('\n')[0], /мелкий.*Блокирует merge: поднято судьёй гейта/);
});

test('судья: в sticky — решение, причина у снятой находки и отсутствие строки без судьи', JUDGE_SKIP, async () => {
  const sticky = async (mode) => (await runJudged(releaseAll, { reviews: both(soft), env: { REVIEW_JUDGE: mode } })).calls;
  const on = await sticky('1');
  assert.match(on.upsertSticky[0], /Блокеры сняты судьёй гейта: 1/);
  assert.match(on.upsertSticky[0], /> ⚖️ Судья гейта \([^)]+\): пропустить — догадка\. Снято блокеров 1, поднято находок 0\.\n/);
  assert.match(on.postReview[0].inline[0].body, /Не блокирует merge: снято судьёй гейта — вкусовое/);
  const shadow = await sticky('shadow');
  assert.match(shadow.upsertSticky[0], /Тень: решение не применено/);
  assert.match(shadow.upsertSticky[0], /Merge заблокирован/);
  assert.doesNotMatch((await sticky('0')).upsertSticky[0], /Судья гейта/);
});

test('судья: auto-triage не закрывает нить поднятой находки', JUDGE_SKIP, async () => {
  const resolved = async (mode) => {
    const ids = [];
    await runJudged(promoteSmall, {
      reviews: both(inDiff), env: { REVIEW_STRICT: '1', REVIEW_JUDGE: mode, REVIEW_AUTO_TRIAGE: '1' },
      mutateDeps: (deps) => {
        deps.github.listUnresolvedReviewThreads = async () => [{
          id: 't1', path: 'bar.ts', line: 2,
          comments: [{ body: `${MARKERS.inline}\n🟡 **minor: мелкий**\n\nb`, author: 'github-actions[bot]', user: { login: 'github-actions[bot]', type: 'Bot' } }],
        }];
        deps.github.resolveReviewThread = async (id) => { ids.push(id); };
        deps.github.replyToReviewThread = async () => {};
      },
    });
    return ids;
  };
  assert.deepEqual(await resolved('0'), ['t1'], 'обычный minor закрывается');
  assert.deepEqual(await resolved('1'), [], 'на этой нити стоит блок');
});

test('экспорт: возраст находки совпадает с футером sticky (RFC 13)', JUDGE_SKIP, async () => {
  const first = await runJudged(releaseAll, { reviews: both(inDiff), env: { REVIEW_JUDGE: '0' } });
  const footer = (r) => JSON.parse(MARKERS.dataRe.exec(r.calls.upsertSticky[0])[1].trim());
  assert.equal(first.payload.findings[0].seen, undefined, 'первый прогон — без возраста, как в футере');
  const second = await runJudged(releaseAll, {
    reviews: both(inDiff), env: { REVIEW_JUDGE: '0' },
    mutateDeps: (deps) => { deps.github.readPriorStickyData = async () => footer(first); },
  });
  assert.deepEqual(second.payload.findings.map((f) => f.seen), footer(second).findings.map((f) => f.seen));
  assert.equal(second.payload.findings[0].seen, 2);
  assert.equal(second.payload.runIndex, footer(second).runIndex);
});
