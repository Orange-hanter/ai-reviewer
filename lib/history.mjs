/**
 * История находки между прогонами (RFC 13): номер прогона по PR и возраст каждой находки.
 * Хранит её футер sticky: `runIndex` и у повторившихся находок `seen` и `firstSeenSha`.
 *
 * Возраст считает только Rust (rust/src/history.rs), JS-копии нет: без бинаря находки остаются
 * без возраста, и следующий прогон начнёт счёт заново.
 */

import { rustModule } from './rust-bin.mjs';

const runRust = rustModule('history');

/** Номер этого прогона. `runs` футера — окно из 5, поэтому счётчик отдельный; старый футер без него — длина окна. */
export function nextRunIndex(prior) {
  return (prior?.runIndex ?? prior?.runs?.length ?? 0) + 1;
}

const slim = (list) => (list || []).map(({ file, line, title, fp, seen, firstSeenSha }) => ({
  file, line, title, fp, seen, firstSeenSha,
}));

/**
 * Пишет `seenCount` и `firstSeenSha` в каждую находку. Вызывать один раз за прогон, после
 * attachFingerprints: сопоставление идёт по отпечатку кода.
 * @param {object[]} findings
 * @param {object[]} priorFindings находки прошлого прогона, прошедшие filterStalePriorFindings
 * @param {{sha?: string, priorSha?: string}} shas
 */
export function annotateFindingAge(findings, priorFindings, { sha = '', priorSha = '' } = {}) {
  if (!findings?.length) return;
  const r = runRust('findingAges', { findings: slim(findings), prior: slim(priorFindings), sha, priorSha });
  r?.ages.forEach((age, i) => Object.assign(findings[i], age));
}
