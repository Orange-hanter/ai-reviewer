/**
 * Судья гейта (RFC 13): досье для модели, вызов модели и применение её вердикта в коридоре.
 * Стадию прогона собирает runJudgeStage в pipeline.mjs.
 *
 * Считает только Rust (rust/src/gate_judge.rs — там же рельсы и текст промпта), JS-копии нет: без
 * бинаря чистые функции возвращают null, и решает детерминированный гейт.
 */

import { usageEventFields } from './cost.mjs';
import { getProfile } from './profile.mjs';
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

/** Есть ли в досье что решать: мягкий блокер, который можно снять, или находка, которую можно поднять. */
export function judgeHasChoice(dossier) {
  return dossier.findings.some((f) => f.canPromote || (f.isBlocker && !f.isHard));
}

/**
 * Сообщения для модели судьи; вставка `prompts.judgeExtra` — из активного профиля.
 * @returns {{role: string, content: string}[]|null} null — нет бинаря
 */
export function buildJudgeMessages({ dossier }) {
  return runRust('buildMessages', { dossier, judgeExtra: getProfile().prompts?.judgeExtra || '' });
}

/**
 * Единственный внешний эффект судьи. Ошибка модели уходит вызывающему: он оставляет
 * детерминированный исход.
 */
export function createJudgeRunner(cfg, { ollama, observability }) {
  /** @param {object} dossier выход buildJudgeDossier. @returns {Promise<object>} ответ модели как есть */
  async function judgeGate(dossier) {
    const messages = buildJudgeMessages({ dossier });
    if (!messages) throw new Error('судья гейта: нет бинаря gate_judge');
    const { model, temperature } = cfg.judge;
    const t0 = Date.now();
    const log = (fields) => observability?.logEvent('llm_call', {
      callType: 'judge',
      model,
      duration_ms: Date.now() - t0,
      prompt_chars: messages.reduce((n, m) => n + m.content.length, 0),
      ...fields,
    });
    try {
      const verdict = await ollama.chatJson(messages, model, { temperature, callType: 'judge' });
      log({ ok: true, ...usageEventFields(verdict?.__usage || null) });
      return verdict;
    } catch (e) {
      log({ ok: false, error: e.message?.slice(0, 200) });
      throw e;
    }
  }
  return { judgeGate };
}
