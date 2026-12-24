/**
 * Код, на который ссылается находка, для входа verifier'а (RFC 25). Отбор и рендер — в Rust
 * (`rust/src/callees.rs`, операция `calleeContext` бинаря `diff`); здесь только чтение файлов и
 * данные графа. Без бинаря блока нет: вход verifier'а прежний.
 */

import { calleeContext } from './diff.mjs';

/** Файлов на вызов verifier'а: сверх — блок короче, а не прогон дольше. */
const MAX_FILES = 80;
/** Больше — сгенерированный код: читать его судье незачем. */
const MAX_FILE_CHARS = 512 * 1024;
/** Файл находки → её импорты и импортёры → их тексты; четвёртый проход только собирает. */
const MAX_ROUNDS = 4;

/** Тело записи `readOutsideFile` (`### path` + кавычки). */
function entryText(entry) {
  const m = /^### [^\n]*\n```\n([\s\S]*)\n```$/.exec(String(entry ?? ''));
  return m && m[1].length <= MAX_FILE_CHARS ? m[1] : null;
}

/**
 * Что граф знает о файлах находок: все пути (для алиасов `@/…`) и кто импортирует каждый файл.
 * Граф, построенный от `appDir`, отдаёт пути без этого префикса.
 */
export function calleeGraph(index, files, appDir = '') {
  const prefix = appDir ? `${appDir.replace(/\/+$/, '')}/` : '';
  const variants = (p) => (prefix && !p.startsWith(prefix) ? [p, `${prefix}${p}`] : [p]);
  const known = [...(index?.indexedFiles || [])].flatMap(variants);
  const importers = {};
  for (const file of files) {
    const node = index?.fileNodeByPath?.get(file)
      ?? (prefix && file.startsWith(prefix) ? index?.fileNodeByPath?.get(file.slice(prefix.length)) : null);
    const own = new Set();
    for (const e of node ? index.inbound.get(String(node.id)) || [] : []) {
      if (!/^imports(_from)?$/.test(String(e.relation || ''))) continue;
      const src = String(e.source_file || index.byId.get(String(e.source ?? ''))?.source_file || '');
      // путь в том же виде, что у файла находки
      if (src) own.add(node.source_file === file ? src : `${prefix}${src}`);
    }
    own.delete(file);
    if (own.size) importers[file] = [...own];
  }
  return { known, importers };
}

/**
 * @param {Array<{index: number, file: string, line: number, title: string, body: string}>} candidates
 * @param {{ read: (path: string) => Promise<string|null>, graphIndex?: object|null, appDir?: string,
 *   margin?: number, maxChars?: number }} opts
 * @returns {Promise<{ text: string, metrics: object }|null>} null — бинаря нет
 */
export async function collectCallees(candidates, { read, graphIndex = null, appDir = '', margin = 80, maxChars = 12_000 }) {
  const { known, importers } = calleeGraph(graphIndex, new Set(candidates.map((c) => c.file)), appDir);
  const files = {};
  const tried = new Set();
  let result = null;
  for (let round = 0; round < MAX_ROUNDS; round++) {
    result = calleeContext({ candidates, files, known, importers, margin, maxChars });
    if (!result) return null;
    let added = 0;
    for (const group of result.needs) {
      for (const path of group) {
        if (files[path] != null) break;
        if (tried.has(path)) continue;
        if (Object.keys(files).length >= MAX_FILES) break;
        tried.add(path);
        const text = entryText(await read(path).catch(() => null));
        if (text == null) continue;
        files[path] = text;
        added++;
        break;
      }
    }
    if (!added) break;
  }
  return { text: result.text, metrics: { ...result.metrics, files: Object.keys(files).length } };
}
