/**
 * Судья гейта (RFC 13): досье для модели и применение её вердикта в коридоре. Чистые функции без
 * сети; пайплайн их пока не зовёт.
 *
 * Считает только Rust (rust/src/gate_judge.rs — там же рельсы), JS-копии нет: без бинаря обе
 * функции возвращают null, и решает детерминированный гейт.
 */

import { rustModule } from './rust-bin.mjs';

const runRust = rustModule('gate_judge');

/**
 * Находки в бинарь едут по индексам: блокеры и кластеры гейта — ссылки на те же объекты. Блокер не
 * из набора — ошибка вызывающего: молча потерянный блокер превратился бы в пропуск merge.
 */
function gateInput(findings, blockers, clusters) {
  const at = new Map(findings.map((f, i) => [f, i]));
  const index = (f) => {
    if (!at.has(f)) throw new Error('судья гейта: блокер или кластер не из переданного набора находок');
    return at.get(f);
  };
  return { findings, blockers: blockers.map(index), clusters: clusters.map((g) => g.map(index)) };
}

/**
 * Досье — вход модели: поля находок без кода, история прогонов, детерминированный исход, пороги.
 * `id` находки — её индекс в `findings`.
 * @param {object} input
 * @param {object[]} input.findings набор после гейта, скоринга и расчёта возраста
 * @param {object[]} input.blockers `resolveBlockers().blockers`
 * @param {object[][]} input.clusters `resolveBlockers().clusters`
 * @param {{blockOn: string[]}} input.gate
 * @param {number} input.runIndex номер этого прогона по PR
 * @param {object[]} [input.runs] прошлые прогоны из футера sticky
 * @param {number} input.promoteMin
 * @param {number} [input.minorQuorum]
 * @param {number} [input.maxFindings] кластеры блокеров остаются и сверх предела
 * @returns {object|null} null — нет бинаря
 */
export function buildJudgeDossier({
  findings, blockers, clusters, gate, runIndex, runs = [], promoteMin, minorQuorum = 5, maxFindings = 60,
}) {
  return runRust('buildDossier', {
    ...gateInput(findings, blockers, clusters), blockOn: gate.blockOn, runIndex, runs, promoteMin, minorQuorum, maxFindings,
  });
}

/**
 * Применяет вердикт модели и помечает находки `judgeReleased` / `judgePromoted` + `judgeReason`.
 * Набор не меняется: судья решает про блокировку, а не про видимость.
 *
 * `decision: null` в ответе — вердикт не разобран, исход детерминированный. В `shadow` исход тоже
 * детерминированный, а что решил бы судья — в `judgeWouldBlock`, `released` и `promoted`.
 * @param {object} input
 * @param {{decision: 'block'|'pass', reason?: string, release?: {id: number, why?: string}[], promote?: {id: number, why?: string}[]}} input.verdict ответ модели как есть
 * @param {{blockOn: string[], promoteMin: number, minorQuorum?: number, shadow?: boolean}} input.opts
 * @returns {object|null} null — нет бинаря
 */
export function applyJudgeVerdict({ verdict, findings, blockers, clusters, opts }) {
  const { blockOn, promoteMin, minorQuorum = 5, shadow = false } = opts;
  const r = runRust('applyVerdict', {
    ...gateInput(findings, blockers, clusters), verdict: verdict ?? null, blockOn, promoteMin, minorQuorum, shadow,
  });
  if (r === null) return null;
  const { marks, ...result } = r;
  // Перенесённая находка (RFC 05) приезжает с пометками своего прогона — вердикт этого их заменяет.
  for (const f of findings) for (const key of ['judgeReleased', 'judgePromoted', 'judgeReason']) delete f[key];
  for (const { index, set } of marks) Object.assign(findings[index], set);
  return { ...result, blockers: result.blockers.map((i) => findings[i]) };
}
