// Рабочее дерево против головы PR (REL-015). Дифф приходит из GitHub по номеру PR, а контекст файлов,
// граф, prescan и окна verifier'а читаются с диска. Workflow, который чекаутит не тот коммит (ручной
// запуск без `ref` — это main), даёт ревью чужого кода: verifier подтверждает «поле не объявлено»,
// потому что в main его ещё нет.
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';

const execFileP = promisify(execFile);
const SHA = /^[0-9a-f]{40}(?:[0-9a-f]{24})?$/;

/**
 * Содержит ли HEAD рабочего дерева голову PR: сам этот коммит, merge-коммит PR или их потомок.
 * @param {string} headSha
 * @param {{cwd?: string, exec?: Function}} [opts]
 * @returns {Promise<{ok: boolean|null, head: string}>} `ok: null` — судить не по чему (нет git,
 *   мелкий клон без истории): это не расхождение, предупреждать не о чем.
 */
export async function checkoutHasHead(headSha, { cwd = process.cwd(), exec = execFileP } = {}) {
  const git = async (...args) => String((await exec('git', ['-C', cwd, ...args], { timeout: 10_000 })).stdout).trim();
  if (!SHA.test(headSha || '')) return { ok: null, head: '' };
  let head = '';
  try {
    head = await git('rev-parse', 'HEAD');
    if (head === headSha) return { ok: true, head };
    // Родители читаются и в мелком клоне, где самих родительских коммитов нет.
    const commit = await git('cat-file', '-p', 'HEAD');
    const parents = [...commit.split('\n\n', 1)[0].matchAll(/^parent ([0-9a-f]+)$/gm)].map((m) => m[1]);
    if (parents.includes(headSha)) return { ok: true, head };
    if (await git('rev-parse', '--is-shallow-repository') === 'true') return { ok: null, head };
  } catch {
    return { ok: null, head };
  }
  try {
    // Код 1 у обеих команд — ответ «нет»: коммита в полном клоне нет вовсе либо он не предок. Прочие
    // коды (128 — битый репозиторий) — сбой git, а не расхождение. Наличие проверяется отдельно:
    // merge-base на отсутствующем коммите тоже выходит с 128.
    await git('cat-file', '-e', headSha);
    await git('merge-base', '--is-ancestor', headSha, 'HEAD');
    return { ok: true, head };
  } catch (e) {
    return { ok: e?.code === 1 ? false : null, head };
  }
}

/** Заметка для лога и отчёта; пусто — дерево то или проверить нечем. */
export function checkoutNote({ ok, head }, headSha) {
  if (ok !== false) return '';
  return `Рабочее дерево не от этого PR: HEAD \`${head.slice(0, 7)}\` не содержит \`${headSha.slice(0, 7)}\`. `
    + 'Контекст файлов прочитан из другого кода — находки и блокировка могут быть ложными. '
    + 'Проверьте, какой коммит чекаутит workflow.';
}
