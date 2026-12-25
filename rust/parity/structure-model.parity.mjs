/**
 * Parity: Rust structure_identity / structure_context / structure_drift / structure_export
 * ↔ JS-копии в lib/structure-{identity,context,drift,export}.mjs.
 *
 * Запуск: node rust/parity/structure-model.parity.mjs   (требует cargo build)
 *
 * Сравнение идёт через обёртки: AI_REVIEWER_<MOD>_FORCE_JS читается на каждый вызов. Сверяется
 * JSON.stringify результата, то есть и порядок ключей: артефакты пишутся на диск как есть.
 *
 * Корпус — псевдослучайные снапшоты с фиксированным seed. Имена и id подобраны под места, где
 * порты расходятся: сортировка localeCompare (регистр, пунктуация, цифры, не-ASCII), граница
 * слова в regex, разметка markdown, пустые и отсутствующие поля.
 */
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { defaultRustBin } from '../../lib/rust-bin.mjs';
import { reconcileIdentity } from '../../lib/structure-identity.mjs';
import { buildStructureContext } from '../../lib/structure-context.mjs';
import {
  applyStructureWaivers, computeStructureDrift, reconcileStructureFindings,
  suggestObligationLinks, triageStructureFindings,
} from '../../lib/structure-drift.mjs';
import { buildStructureMarkdown } from '../../lib/structure-export.mjs';

const MODULES = ['structure_identity', 'structure_context', 'structure_drift', 'structure_export'];
for (const name of MODULES) {
  if (!existsSync(defaultRustBin(name))) {
    console.error(`нет бинаря ${name} — сначала cargo build`);
    process.exit(1);
  }
}

function side(forceJs, fn) {
  for (const name of MODULES) {
    const key = `AI_REVIEWER_${name.toUpperCase()}_FORCE_JS`;
    if (forceJs) process.env[key] = '1'; else delete process.env[key];
  }
  try {
    return { value: JSON.stringify(fn()) };
  } catch (error) {
    return { error: error.message };
  }
}

let compared = 0;
const failures = [];
function check(label, fn) {
  compared += 1;
  const js = side(true, fn);
  const rust = side(false, fn);
  try {
    assert.deepEqual(rust, js);
  } catch {
    const a = js.value ?? `ошибка: ${js.error}`;
    const b = rust.value ?? `ошибка: ${rust.error}`;
    let at = 0;
    while (at < a.length && a[at] === b[at]) at += 1;
    failures.push(`${label}\n    js:   …${a.slice(Math.max(0, at - 80), at + 160)}\n    rust: …${b.slice(Math.max(0, at - 80), at + 160)}`);
  }
  return js;
}

// mulberry32: корпус одинаков в каждом прогоне
function random(seed) {
  let state = seed;
  return () => {
    state = (state + 0x6d2b79f5) | 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const LABELS = ['validate()', 'Validate()', 'validate_all', 'audit', '.login()', 'x', 'x:y', 'User.save()', 'a|b', '`tick`', 'é()', 'проверка()', 'fn2', 'fn10', 'A-b', 'a b', '$store', ''];
const DIRS = ['src/api', 'src/core', 'src/Auth', 'lib/a-b', 'src/ünï', 'docs'];
const KINDS = ['function', 'method', 'class'];
const STATUSES = ['covered', 'partial', 'missing', 'unverifiable'];

function snapshot(seed, size) {
  const next = random(seed);
  const pick = (list) => list[Math.floor(next() * list.length)];
  const some = (list, p) => list.filter(() => next() < p);
  const entities = Array.from({ length: size }, (_, i) => {
    const label = pick(LABELS);
    const path = `${pick(DIRS)}/${pick(['a', 'B', 'zz', 'auth-v2'])}.ts`;
    return {
      observedId: `entity:${path}:${label}:${i}`,
      label,
      ...(next() < 0.7 ? { qualifiedName: `${path}#${label}` } : {}),
      kind: pick(KINDS),
      ...(next() < 0.5 ? { signature: `${label}: void` } : {}),
      path,
      boundaryId: next() < 0.8 ? `boundary:${path.split('/').slice(0, 2).join('/')}` : null,
      ...(next() < 0.5 ? { lineageId: `lineage:${i}` } : {}),
    };
  });
  const ids = entities.map((e) => e.observedId);
  const contracts = entities.filter(() => next() < 0.6).map((e, i) => ({
    id: `contract:${e.label}:${i}`, entityRef: e.observedId, kind: pick(['signature', 'entrypoint']),
  }));
  const contractIds = contracts.map((c) => c.id);
  const dependencies = ids.length ? Array.from({ length: size * 2 }, (_, i) => ({
    ...(next() < 0.8 ? { id: `edge:${i}` } : {}), from: pick(ids), to: pick(ids), relation: pick(['calls', 'imports']),
  })) : [];
  const facts = {
    kind: 'structure_facts',
    generatedAt: '2026-09-02T00:00:00.000Z',
    fingerprint: `facts-${seed}`,
    provenance: {
      headSha: 'abcdef1', branchRef: 'main', graphStatus: pick(['fresh', 'fresh', 'stale']), truncated: next() < 0.3,
    },
    facts: {
      boundaries: [...new Set(entities.map((e) => e.boundaryId).filter(Boolean))].map((id) => ({
        id, kind: 'module', name: pick(['api|x', 'core\nline', id]), paths: [id.slice(9)],
      })),
      entities,
      contracts,
      dependencies,
      testCases: contractIds.slice(0, 6).map((id, i) => ({ path: `test/${pick(['a', 'B', 'é'])}${i}.test.ts`, targetContractRefs: [id] })),
    },
  };
  const obligations = Array.from({ length: 12 }, (_, i) => ({
    id: `obl:${pick(['b', 'A', 'a', '10', '9'])}:${i}`,
    status: pick(['confirmed', 'confirmed', 'draft']),
    statement: `The ${pick(LABELS)} call must reject; see ${pick(LABELS)}.`,
    docRef: next() < 0.8 ? `docs/${pick(['auth-v2', 'api', 'core'])}/spec.md` : null,
    ...(next() < 0.4 ? { moduleRef: pick(['api', 'core']) } : {}),
    contentHash: `hash-${i}`,
    contractRefs: next() < 0.5 ? [] : [...some(contractIds, 0.1), ...(next() < 0.3 ? ['contract:gone'] : [])],
  }));
  const contractScenarios = obligations.map((o, i) => ({
    obligationRef: o.id,
    contractRefs: o.contractRefs,
    kind: pick(['happy', 'error|path']),
    status: pick(STATUSES),
    statusReason: pick(['no direct test', 'a `b`\nc', '']),
    evidence: some(['receipt:b', 'receipt:a', 'receipt:a', `r:${i}`], 0.5),
    missingEvidence: some(['direct_test', 'assertion'], 0.5),
  }));
  const count = () => ({ found: Math.floor(next() * 100), hit: Math.floor(next() * 50) });
  const assessment = {
    kind: 'structure_assessment',
    fingerprint: `assessment-${seed}`,
    factsFingerprint: facts.fingerprint,
    obligationsRevision: 'rev-1',
    temporalAlignment: pick(['aligned', 'stale']),
    hints: Array.from({ length: seed % 5 === 0 ? 60 : 18 }, (_, i) => ({
      ruleId: `rule.${pick(['x', 'Y'])}${i}`,
      priority: pick(['high', 'medium', 'info']),
      remediation: pick(['Add a test', '# not a | heading\n`x`', '\\esc']),
      subjectRefs: [pick([...ids, ...contractIds, 'none'])],
      evidence: some(['e:``x', 'e:1'], 0.5),
      missingEvidence: some(['m|1', 'm2'], 0.5),
    })),
    assessments: {
      dataQuality: { unresolvedJoinRate: pick([null, 0, 0.12345, 1, 0.0005, 0.3335]) },
      codeCoverage: { totals: next() < 0.5 ? null : { lines: count(), functions: count(), branches: count() } },
      contractScenarios,
      dependencyRisk: {
        highFanIn: some(ids, 0.2).map((entityRef) => ({
          entityRef, fanIn: Math.floor(next() * 40), executionStatus: pick(['executed', 'unknown']), crossBoundaryCallers: Math.floor(next() * 5),
        })),
      },
    },
  };
  return { facts, assessment, obligations, next, pick, some };
}

const NOW = new Date('2026-09-15T12:00:00.000Z');
const EXPIRES = ['2026-10-01T00:00:00.000Z', '2026-09-01', '2026-09-15T12:00:01', 'Dec 31, 2026', 'мусор', null, 1_900_000_000_000];

for (let seed = 1; seed <= 30; seed += 1) {
  const s = snapshot(seed, seed % 7 === 0 ? 0 : 5 + seed * 2);
  const { facts, assessment, obligations } = s;
  const entities = facts.facts.entities;

  // прошлый снапшот: часть сущностей перенесена, переименована, удалена или раздвоена
  const previous = entities.flatMap((e, i) => {
    const roll = s.next();
    if (roll < 0.3) return [e];
    if (roll < 0.5) return [{ ...e, observedId: `old:${i}`, path: `old/${e.path}` }];
    if (roll < 0.6) return [{ ...e, observedId: `old:${i}`, label: `old ${e.label}` }];
    if (roll < 0.7) return [{ ...e, observedId: `old:${i}:B` }, { ...e, observedId: `old:${i}:a` }];
    return roll < 0.8 ? [{ ...e, observedId: `gone:${i}`, qualifiedName: `gone${i}` }] : [];
  });
  check(`identity #${seed}`, () => reconcileIdentity(entities, previous));

  const scopeRefs = [s.pick(DIRS), `${s.pick(DIRS)}/`, ...(entities.length ? [s.pick(entities).observedId] : [])];
  const contractRefs = s.some(facts.facts.contracts.map((c) => c.id), 0.2);
  for (const [name, extra] of Object.entries({
    default: {},
    deep: { dependencyDepth: 3, limits: { maxDepth: 3, maxEdges: 7 } },
    tight: { tokenBudget: 256, limits: { maxSeeds: 3 } },
    infinite: { tokenBudget: Infinity, limits: { maxBytes: Infinity, maxEdges: Infinity } },
    snapshot: { headSha: undefined, snapshotFingerprint: facts.fingerprint, taskRef: 'T-1' },
  })) {
    check(`context #${seed} ${name}`, () => buildStructureContext({
      facts, assessment, headSha: 'abcdef1', scopeRefs, contractRefs, ...extra,
    }));
  }

  check(`suggest #${seed}`, () => suggestObligationLinks(obligations, facts.facts));
  check(`suggest #${seed} limit 1`, () => suggestObligationLinks(obligations, facts.facts, { limit: 1 }));
  const driftInput = {
    facts,
    assessment,
    obligationsExport: { revision: 'rev-1', obligations },
    confirmedClaims: [
      { id: 'claim:1', status: 'confirmed', kind: 'entity_exists', subjectRef: entities[0]?.observedId ?? 'none', contentHash: 'h' },
      { id: 'claim:2', status: 'confirmed', kind: 'contract_exists', subjectRef: 'contract:none' },
      { id: 'claim:3', status: 'draft', kind: 'contract_exists', subjectRef: 'contract:none' },
    ],
  };
  const drift = JSON.parse(check(`drift #${seed}`, () => computeStructureDrift(driftInput)).value);
  const findings = drift.findings;

  const prior = findings.filter(() => s.next() < 0.7).map((f) => ({
    ...f, status: s.pick(['open', 'pending_verify', 'resolved', 'superseded']), firstSeenSnapshot: 'snap-0', note: 'x',
  }));
  const current = findings.filter(() => s.next() < 0.6);
  check(`reconcile #${seed}`, () => reconcileStructureFindings(prior, current, 'snap-2'));
  const waivers = findings.map((f, i) => ({
    findingFingerprint: f.fingerprint, owner: s.pick(['team', 'team', '']), reason: 'legacy', expiresAt: EXPIRES[i % EXPIRES.length],
  }));
  const waived = JSON.parse(check(`waivers #${seed}`, () => applyStructureWaivers(findings, waivers, NOW)).value);
  check(`triage #${seed}`, () => triageStructureFindings(waived));
  check(`triage #${seed} limit 3`, () => triageStructureFindings(prior, { limit: 3 }));

  check(`markdown #${seed}`, () => buildStructureMarkdown({ facts, assessment }));
  check(`markdown #${seed} owner`, () => buildStructureMarkdown({ facts, assessment }, { owner: 'team', generatedAt: NOW.toISOString() }));
}

const { facts, assessment } = snapshot(3, 8);
check('context: без пина', () => buildStructureContext({ facts, assessment }));
check('context: чужой headSha', () => buildStructureContext({ facts, assessment, headSha: 'fff' }));
check('context: чужой fingerprint', () => buildStructureContext({ facts, assessment, snapshotFingerprint: 'fff' }));
check('context: assessment от другого снапшота', () => buildStructureContext({
  facts, assessment: { ...assessment, factsFingerprint: 'other' }, headSha: 'abcdef1',
}));
for (const empty of [undefined, null, []]) {
  check(`пустые списки (${empty})`, () => [
    suggestObligationLinks(empty, facts.facts), reconcileStructureFindings(empty, empty, 's'),
    applyStructureWaivers(empty, empty, NOW), triageStructureFindings(empty),
  ]);
}

if (failures.length) {
  console.error(`structure-model parity: ${failures.length} расхождений из ${compared}`);
  for (const f of failures.slice(0, 12)) console.error(`  ✗ ${f}`);
  process.exit(1);
}
console.log(`structure-model parity: ${compared} сравнений, расхождений нет`);
