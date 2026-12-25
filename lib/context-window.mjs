/**
 * Окна контекста: вокруг строк-кандидатов (verifier) и вокруг изменённых строк (advisors
 * и жюри, RFC 07). Оба читателя пользуются одной функцией окон, но центрируются на разном:
 * verifier знает строку находки, advisors — только то, какие строки трогает PR.
 *
 * Verifier Pass B получает содержимое файлов из той же карты, что и основное ревью
 * (`readChangedFiles` в lib/diff.mjs): каждая запись — `### path` + тело в тройных
 * кавычках, до `limits.maxFileLines` строк (1500). Для второго прохода это почти
 * всегда лишнее: verifier проверяет 1–2 конкретные строки на файл, а платит за весь
 * файл — и делает это моделью, отличной от advisor'ов, то есть без всякого шанса
 * на попадание в кэш префикса.
 *
 * Здесь — чистая функция окон: вокруг каждой строки-кандидата берётся ±margin строк,
 * пересекающиеся окна сливаются, пропуски заменяются маркером `… (lines N–M not shown)`
 * (английский — как и весь промпт с 0.6; текст маркера цитируют системные промпты).
 * Маркер обязателен и в голове, и в хвосте: без него реальные номера строк невосстановимы,
 * а verifier обязан отвечать номером строки из исходного файла, а не из вырезки.
 *
 * Записи-маркеры добавленных файлов (`addedFileMarker` в lib/diff.mjs — заголовок без
 * тела в кавычках) проходят насквозь: резать там нечего.
 *
 * Логика — Rust (rust/src/context_window.rs). Функции `*Js` — копия для запуска без бинаря
 * (RFC 20), сверка — rust/parity/gate-modules.parity.mjs.
 */

import { rustModule } from './rust-bin.mjs';

const runRust = rustModule('context_window');

/** NaN и ±Infinity — строками: в JSON их нет, JSON.stringify молча дал бы null (= 0). */
const num = (n) => (typeof n === 'number' && !Number.isFinite(n) ? String(n) : n);

/** Карта «путь → запись» парами; запись — текст, как её читает и JS-копия. */
const pairs = (map) => [...(map || [])].map(([path, entry]) => [path, String(entry ?? '')]);

/** Заголовок + тело записи contentMap; null — запись не в формате «### path ```body```». */
function splitEntry(entry) {
  const m = /^(### [^\n]*)\n```\n([\s\S]*)\n```$/.exec(String(entry ?? ''));
  return m ? { head: m[1], body: m[2] } : null;
}

/** Слить пересекающиеся и соприкасающиеся интервалы (вход не обязан быть отсортирован). */
function mergeRanges(ranges) {
  const sorted = [...ranges].sort((a, b) => a[0] - b[0]);
  const out = [];
  for (const [s, e] of sorted) {
    const last = out[out.length - 1];
    // `s <= last[1] + 1` — соприкасающиеся окна тоже сливаем: маркер «пропущено 0 строк»
    // между ними был бы враньём.
    if (last && s <= last[1] + 1) last[1] = Math.max(last[1], e);
    else out.push([s, e]);
  }
  return out;
}

const skipMarker = (from, to) => `… (lines ${from}–${to} not shown)`;

/**
 * Вырезать из записи contentMap окна ±margin вокруг строк `lines`.
 * Возвращает запись в том же формате (заголовок + тройные кавычки).
 *
 * Запись возвращается БЕЗ изменений, когда: формат не распознан (маркер добавленного
 * файла), список строк пуст (нечего центрировать — отдаём файл целиком) или окна
 * покрывают файл целиком (резать нечего).
 */
export function windowFileEntry(entry, lines, { margin = 80 } = {}) {
  const text = String(entry ?? '');
  const r = runRust('window', { entry: text, lines: (lines || []).map(Number), margin: num(margin) });
  if (r === null) return windowFileEntryJs(entry, lines, { margin });
  return r === text ? entry : r;
}

function windowFileEntryJs(entry, lines, { margin }) {
  const parts = splitEntry(entry);
  if (!parts) return entry;
  const centers = (lines || []).map(Number).filter((n) => Number.isFinite(n) && n > 0);
  if (!centers.length) return entry;

  const bodyLines = parts.body.split('\n');
  const total = bodyLines.length;
  const windows = mergeRanges(centers.map((n) => [
    Math.max(1, n - margin),
    Math.min(total, n + margin),
  ]).filter(([s, e]) => s <= e && s <= total));
  if (!windows.length) return entry;
  if (windows.length === 1 && windows[0][0] === 1 && windows[0][1] === total) return entry;

  const out = [];
  let prev = 0;
  for (const [s, e] of windows) {
    if (s > prev + 1) out.push(skipMarker(prev + 1, s - 1));
    out.push(...bodyLines.slice(s - 1, e));
    prev = e;
  }
  if (prev < total) out.push(skipMarker(prev + 1, total));
  return `${parts.head}\n\`\`\`\n${out.join('\n')}\n\`\`\``;
}

/**
 * Контекст изменённых файлов для advisors и жюри (RFC 07): в каждом файле — окна ±margin
 * вокруг строк, которые PR трогает, а не файл целиком.
 *
 * Центр окна здесь другой, чем у verifier'а, и другим быть не может: advisors бегут ДО
 * первой находки, кандидатов ещё нет. Единственный детерминированный центр на этой стадии —
 * `validLines` из parseDiff: номера RIGHT-стороны для `+`-строк и контекстных строк хунка.
 *
 * Файл короче `minChars` отдаётся целиком: там, где файл помещается в пару окон, усечение
 * не экономит ни байта, а риск утверждения об отсутствии по вырезке берёт целиком.
 *
 * `margin = 0` — это ВЫКЛЮЧЕНО (окна не считаются вовсе, карта возвращается как есть), а не
 * «окно нулевой ширины» (оставить только сами изменённые строки) — ровно наоборот по смыслу.
 * Это и есть откат решения одной переменной.
 *
 * @param {Map<string, string>} contentMap записи из readChangedFiles
 * @param {Map<string, {validLines: Set<number>}>} files карта parseDiff — центры окон
 * @param {{margin?: number, minChars?: number}} opts
 * @returns {{ map: Map<string, string>, windowed: Set<string>, before: number, after: number }}
 */
export function windowChunkFileContents(contentMap, files, { margin = 40, minChars = 8000 } = {}) {
  const source = contentMap || new Map();
  if (margin > 0 && source.size) {
    const entries = pairs(source);
    const validLines = entries.map(([path]) => [path, { validLines: [...(files?.get(path)?.validLines || [])] }]);
    const r = runRust('chunks', {
      entries, files: Object.fromEntries(validLines), margin: num(margin), minChars: num(minChars),
    });
    if (r !== null) {
      const cut = new Map(r.windowed);
      return {
        map: new Map(entries.map(([path, entry]) => [path, cut.get(path) ?? entry])),
        windowed: new Set(cut.keys()), before: r.before, after: r.after,
      };
    }
  }
  return windowChunkFileContentsJs(source, files, { margin, minChars });
}

function windowChunkFileContentsJs(source, files, { margin, minChars }) {
  let before = 0;
  for (const [, entry] of source) before += String(entry ?? '').length;
  // Возвращаем ИСХОДНУЮ карту, а не её копию: при выключенных окнах поведение обязано быть
  // побайтово прежним, и лишняя пересборка Map только приглашает расхождение.
  if (!(margin > 0)) return { map: source, windowed: new Set(), before, after: before };

  const map = new Map();
  const windowed = new Set();
  let after = 0;
  for (const [path, entry] of source) {
    const text = String(entry ?? '');
    // Порог считаем по ЗАПИСИ целиком (заголовок + кавычки), как и before/after: иначе
    // «сколько стоит файл» в логе и «попал ли он под порог» — разные величины.
    const lines = text.length > minChars ? [...(files?.get(path)?.validLines || [])] : [];
    const out = lines.length ? windowFileEntryJs(text, lines, { margin }) : text;
    if (out !== text) windowed.add(path);
    map.set(path, out);
    after += out.length;
  }
  return { map, windowed, before, after };
}

/**
 * Строки записи файла (формат readChangedFiles), где используется `symbol`: вызов `symbol(` /
 * `obj.symbol(` как отдельное слово или — для имени с заглавной (React-компонент, тип) — JSX-тег
 * `<Symbol` и аннотация типа (`: Symbol`, `as`/`extends`/`implements`/`satisfies Symbol`). Для blast-находки (RFC 21): строка из графа — место ребра, а не использования
 * (бывает строкой импорта), и окно verifier'а должно стоять там, где проявляется контракт.
 * @returns {number[]} номера строк (с 1) в порядке файла
 */
export function findCallLines(entry, symbol) {
  return runRust('callLines', { entry: String(entry ?? ''), symbol: String(symbol || '') })
    ?? findCallLinesJs(entry, symbol);
}

function findCallLinesJs(entry, symbol) {
  const parts = splitEntry(entry);
  const name = String(symbol || '').trim();
  if (!parts || !/^[\w$]+$/.test(name)) return [];
  const esc = name.replace(/\$/g, '\\$');
  // `S(` и `S<T>(`: аргументы типа — без скобок, `;`, `&&` и `||`, иначе `S < x || y > (z)` сошло
  // бы за вызов
  const call = `(^|[^\\w$])${esc}\\s*(?:<(?:[^();|&]|\\|(?!\\|)|&(?!&))*>\\s*)?\\(`;
  // BLV-010: компонент проявляет контракт в JSX, а не в вызове. BLV-011: тип — в аннотации
  // (`onUpdate: OnUpdate;`, `as S`, `extends S`); строки импорта/ре-экспорта не в счёт.
  const upper = /^[A-Z]/.test(name);
  const jsx = upper ? `|<${esc}(?=[\\s/>]|$)` : '';
  const typeRef = upper ? `|(?::|\\b(?:as|extends|implements|satisfies))\\s*(?:readonly\\s+)?${esc}(?![\\w$])` : '';
  const re = new RegExp(`${call}${jsx}${typeRef}`);
  const importLine = /^\s*(?:import\b|export\b[^;]*\bfrom\b)/;
  const out = [];
  parts.body.split('\n').forEach((line, i) => { if (re.test(line) && !importLine.test(line)) out.push(i + 1); });
  return out;
}

/** Отдельное слово `name` (не часть более длинного идентификатора). */
const wordRe = (name, tail = '') => new RegExp(`(?<![\\w$])${name.replace(/\$/g, '\\$')}(?![\\w$])${tail}`);

/**
 * Как файл упоминает символ (BLV-014):
 *   `absent` — имени в файле нет: граф приписал символу импортёров всего его модуля;
 *   `import` — имя только в `import`/ре-экспорте, дальше не используется;
 *   `used` — всё остальное, включая сомнительное: передача без вызова (`app.use(S)`), импорт под
 *   другим именем, имя лишь в пути импорта, запись не разобрана.
 * @returns {'absent'|'import'|'used'}
 */
export function symbolMention(entry, symbol) {
  return runRust('symbolMention', { entry: String(entry ?? ''), symbol: String(symbol || '') })
    ?? symbolMentionJs(entry, symbol);
}

function symbolMentionJs(entry, symbol) {
  const parts = splitEntry(entry);
  const name = String(symbol || '').trim();
  if (!parts || !/^[\w$]+$/.test(name)) return 'used';
  const word = wordRe(name);
  if (!word.test(parts.body)) return 'absent';
  const clauses = [];
  // Инструкция — от начала строки до пути модуля; `[^;'"]` не даёт выйти за её пределы.
  const js = /^((?:import|export)\b[^;'"]*\bfrom)\s*(['"])[^'"\n]*\2/gm;
  const py = /^(?:from[ \t]+[\w.]+[ \t]+(import[ \t]*(?:\([^)]*\)|[^(\n]*))|(import[ \t][^\n('"]*))$/gm;
  const rest = parts.body.replace(js, (_, clause) => { clauses.push(clause); return ''; })
    .replace(py, (_, from, plain) => { clauses.push(from ?? plain); return ''; });
  const named = clauses.filter((c) => word.test(c));
  return !word.test(rest) && named.length && !named.some((c) => wordRe(name, '\\s+as\\b').test(c)) ? 'import' : 'used';
}

/**
 * Модуль (его текст) мог отдать символ и под другим именем: символ переименован (`S as T`), либо
 * модуль его объявляет и при этом в нём есть `export default` / `module.exports` или символ стоит
 * как значение, а не вызов (`T = S`, `T = wrap(S)`, `{ T: S }`). Отсутствие имени в файле
 * импортёра тогда ничего не доказывает. Для типа значение — только `= S`.
 */
export function exportedUnderOtherName(text, symbol) {
  return anyExportsUnderOtherName([text], symbol);
}

/** То же по нескольким модулям сразу — одним вызовом бинаря. */
export function anyExportsUnderOtherName(texts, symbol) {
  return runRust('exportedUnderOtherName', { texts: texts.map((t) => String(t || '')), symbol: String(symbol || '') })
    ?? texts.some((text) => exportedUnderOtherNameJs(text, symbol));
}

function exportedUnderOtherNameJs(text, symbol) {
  const name = String(symbol || '').trim();
  if (!/^[\w$]+$/.test(name)) return true;
  const body = String(text || '');
  const w = wordRe(name).source;
  if (new RegExp(`${w}\\s+as\\b`).test(body)) return true;
  const declared = new RegExp(`\\b(function\\s*\\*?|class|const|let|var|def|type|interface|enum)\\s+${w}`, 'g');
  const kinds = [...body.matchAll(declared)].map((m) => m[1]);
  if (!kinds.length) return false;
  if (/\bexport\s+default\b|(?<![\w$])exports(?![\w$])/.test(body)) return true;
  if (kinds.every((k) => k === 'type' || k === 'interface')) return new RegExp(`=\\s*\\(*\\s*${w}`).test(body);
  // Вызов `S(…)`, тег `<S` и запись в `export { S }` / `import { S }` другого имени не дают.
  const rest = body.replace(declared, '')
    .replace(/\b(?:import|export)\s*(?:type\s*)?\{[^}]*\}/g, '')
    .replace(new RegExp(`</?${w}|${w}\\s*(?:<[^();]*>\\s*)?\\(`, 'g'), '');
  return new RegExp(w).test(rest);
}

/**
 * Контекст файлов для verifier: только файлы кандидатов, и в них — только окна
 * вокруг строк кандидатов.
 *
 * Файл, у которого ХОТЬ ОДИН кандидат без строки, отдаётся целиком: центрировать окно
 * не на чем, а выкинуть область, к которой относится находка без строки, — значит
 * лишить verifier'а возможности её подтвердить.
 *
 * Файлы вне PR (`outside`, RFC 21) — вызывающий код blast-кандидатов: только окно
 * ±outsideMargin вокруг строки вызова, целиком не отдаются никогда.
 *
 * @param {Map<string, string>} contentMap записи из readChangedFiles
 * @param {Array<{file?: string, line?: number}>} candidates кандидаты verifier'а
 * @param {{ margin?: number, outside?: Map<string, string>, outsideMargin?: number }} [opts]
 * @returns {{ text: string, files: number, before: number, after: number }}
 */
export function buildVerifierFileContents(contentMap, candidates, { margin = 80, outside = null, outsideMargin = 20 } = {}) {
  return runRust('verifier', {
    entries: pairs(contentMap),
    candidates: (candidates || []).map((c) => ({ file: c?.file, line: num(c?.line) })),
    margin: num(margin),
    outside: pairs(outside),
    outsideMargin: num(outsideMargin),
  }) ?? buildVerifierFileContentsJs(contentMap, candidates, { margin, outside, outsideMargin });
}

function buildVerifierFileContentsJs(contentMap, candidates, { margin, outside, outsideMargin }) {
  const byFile = new Map();
  for (const c of candidates || []) {
    const path = c?.file;
    if (!path) continue;
    if (!byFile.has(path)) byFile.set(path, { lines: [], full: false });
    const rec = byFile.get(path);
    const line = Number(c.line);
    if (Number.isFinite(line) && line > 0) rec.lines.push(line);
    else rec.full = true;
  }

  const original = [];
  const kept = [];
  for (const [path, entry] of contentMap || []) {
    const rec = byFile.get(path);
    if (!rec) continue;
    original.push(entry);
    kept.push(rec.full ? entry : windowFileEntryJs(entry, rec.lines, { margin }));
  }
  for (const [path, entry] of outside || []) {
    const rec = byFile.get(path);
    if (!rec?.lines.length || contentMap?.has(path)) continue;
    original.push(entry);
    kept.push(windowFileEntryJs(entry, rec.lines, { margin: outsideMargin }));
  }
  const text = kept.join('\n');
  // `before` считается ровно так же, как собирался старый контекст (join('\n') по тем же
  // записям) — иначе замер в логе сравнивал бы разные величины.
  return { text, files: kept.length, before: original.join('\n').length, after: text.length };
}
