/**
 * Клиент Graphify: blast-radius символов PR по графу кода.
 *
 * Процессы (`graphify`, `git`) и чтение файлов — здесь; индекс графа, разбор ответов и сборка
 * блоков — Rust (rust/src/graphify.rs). Функции `*Js` — копия для запуска без бинаря (RFC 20),
 * сверка — rust/parity/graph-modules.parity.mjs.
 */
import { execFile } from 'node:child_process';
import { access, constants, readFile as readFileDefault } from 'node:fs/promises';
import { dirname, join, resolve, posix } from 'node:path';
import { promisify } from 'node:util';
import { BLAST_PATH_EXTS } from './constants.mjs';
import { rustModule } from './rust-bin.mjs';
import { mapLimit } from './util.mjs';

const runRust = rustModule('graphify');

const execFileP = promisify(execFile);

/** @deprecated импортируйте из `lib/constants.mjs` */
export { BLAST_PATH_EXTS };

/** Строка stdout `graphify affected`: `- label [relation] file:L42`. */
export const AFFECTED_LINE_RE = /^- (.+?) \[([\w_]+)\] (.+?):L?(\d+)\s*$/;

/** Пределы блока для моста; Infinity — строкой: в JSON его нет. */
const limitsPayload = (l) => ({ godNodeThreshold: String(l.godNodeThreshold), maxDepsPerSymbol: String(l.maxDepsPerSymbol) });

const CONF_RANK = { EXTRACTED: 3, INFERRED: 2, AMBIGUOUS: 1 };

function addReason(reasons, reason) {
  reasons[reason] = (reasons[reason] || 0) + 1;
}

/**
 * Ответы `graphify affected` «символ не разрешён». До 0.9.99 — в stdout с exit 0:
 * `No unique node match` (омоним или нет узла) и `No node matching`. С 0.9.111 — в stderr
 * с ненулевым exit: омоним — `Ambiguous: '<name>' matches N nodes …` (3), нет узла —
 * `No unique node match` (4).
 */
const AMBIGUOUS_REPLY_RE = /^Ambiguous: .+ matches \d+ nodes/m;
const UNIQUE_MISS_RE = /No unique node match/;
const UNRESOLVED_REPLY_RE = /No unique node match|No node matching|^Ambiguous: .+ matches \d+ nodes/m;

/** Ответ CLI с ненулевым exit: известный «не разрешён» — текст, остальное — сбой. */
function replyFromExitError(error) {
  // Убитый по таймауту процесс — сбой (`graphify_timeout`), даже если успел что-то напечатать.
  if (typeof error?.code !== 'number' || error.killed || error.signal) return null;
  const text = `${error.stdout || ''}${error.stderr || ''}`;
  return UNRESOLVED_REPLY_RE.test(text) ? text : null;
}

function queryErrorReason(error) {
  if (error?.code === 'ENOENT') return 'graphify_unavailable';
  if (error?.code === 'ETIMEDOUT' || error?.killed) return 'graphify_timeout';
  return 'graphify_error';
}

function emptyMetrics(symbols, extras = {}) {
  const skipReasons = { ...(extras.skip_reasons || {}) };
  const reasons = Object.keys(skipReasons);
  return {
    blocks: [],
    metrics: {
      symbols_total: symbols.length,
      symbols_resolved: 0,
      affected_nonempty: 0,
      graph_fresh: extras.graph_fresh ?? null,
      graph_status: extras.graph_status ?? 'unknown',
      skip_reason: reasons.length === 0 ? 'none' : reasons.length === 1 ? reasons[0] : 'mixed',
      skip_reasons: skipReasons,
      affected_files: [],
      confidence: { EXTRACTED: 0, INFERRED: 0, AMBIGUOUS: 0, unknown: 0 },
      cross_community: 0,
      unresolved_symbols: [],
    },
  };
}

/** Снимает все хвостовые `()` (graphify иногда отдаёт `foo()()`). */
export function bareLabel(label) {
  let s = String(label || '').trim();
  while (s.endsWith('()')) s = s.slice(0, -2);
  return s;
}

function confRank(c) {
  return CONF_RANK[String(c || '').toUpperCase()] || 0;
}

function pushLabel(map, key, node) {
  if (!key) return;
  if (!map.has(key)) map.set(key, []);
  map.get(key).push(node);
}

function escapeMdFragment(s) {
  return String(s || '')
    .replace(/`/g, "'")
    .replace(/\[/g, '(')
    .replace(/\]/g, ')')
    .replace(/\*/g, '∗')
    .replace(/_/g, 'ˍ');
}

/**
 * Индекс graph.json.
 * @param {object} raw — node-link JSON (nodes + links|edges)
 * @param {{ gods?: Array<string|{label?: string}> }|null} [analysis] —
 *   опционально `.graphify_analysis.json` (поле `gods` для маркера god-node)
 */
export function buildGraphIndex(raw, analysis = null) {
  const nodes = Array.isArray(raw?.nodes) ? raw.nodes : [];
  const links = Array.isArray(raw?.links) ? raw.links
    : Array.isArray(raw?.edges) ? raw.edges : [];

  const byId = new Map();
  /** exact label (casefold, with `()`) → nodes */
  const byExactLabel = new Map();
  /** bare label (без `()`) → nodes — как graphify resolve_seed */
  const byBareLabel = new Map();
  /** путь файла → узел самого файла (label = basename): от него идут рёбра imports */
  const fileNodeByPath = new Map();
  /** пути, у которых в графе есть хоть один узел: остальные файлы graphify не индексировал */
  const indexedFiles = new Set();
  for (const n of nodes) {
    if (!n || n.id == null) continue;
    const id = String(n.id);
    byId.set(id, n);
    const label = String(n.label || '');
    const src = String(n.source_file || '');
    if (src) indexedFiles.add(src);
    if (src && label === posix.basename(src)) fileNodeByPath.set(src, n);
    if (label) {
      pushLabel(byExactLabel, label.toLowerCase(), n);
      pushLabel(byBareLabel, bareLabel(label).toLowerCase(), n);
    }
  }

  /** targetId → incoming edges */
  const inbound = new Map();
  for (const e of links) {
    if (!e) continue;
    const t = String(e.target ?? '');
    if (!t) continue;
    if (!inbound.has(t)) inbound.set(t, []);
    inbound.get(t).push(e);
  }

  const gods = new Set();
  for (const g of analysis?.gods || []) {
    const label = typeof g === 'string' ? g : g?.label;
    if (label) gods.add(String(label).toLowerCase());
  }

  return { byId, byExactLabel, byBareLabel, inbound, gods, fileNodeByPath, indexedFiles, nodes, links };
}

/** Файл длиннее не читается как исходник — тот же предел, что у карточек символов. */
const MAX_TEXT_CHARS = 2 * 1024 * 1024;

const payloads = new WeakMap();
const hasId = (n) => n != null && n.id != null;

/**
 * Граф для Rust-моста: только поля, которые там читаются, строки уже приведены. Индекс не
 * меняется, поэтому собирается один раз. null — индекса нет.
 */
export function graphPayload(index) {
  if (!index) return null;
  if (!payloads.has(index)) {
    payloads.set(index, {
      nodes: index.nodes.filter(hasId).map((n) => ({
        id: String(n.id),
        label: String(n.label || ''),
        sourceFile: String(n.source_file || ''),
        sourceLocation: String(n.source_location ?? ''),
        community: n.community ?? null,
        communityName: n.community_name || n.community_label || null,
      })),
      links: index.links.filter(Boolean).map((e) => ({
        source: String(e.source ?? ''),
        target: String(e.target ?? ''),
        relation: String(e.relation || ''),
        sourceFile: String(e.source_file || ''),
        confidence: String(e.confidence || ''),
        ...(e.confidence_score != null ? { confidenceScore: Number(e.confidence_score) } : {}),
      })),
      gods: [...index.gods],
    });
  }
  return payloads.get(index);
}

/** Поля зависимой, которые читает мост. */
const depPayload = (d) => ({
  label: String(d.label || ''), relation: String(d.relation || ''), file: String(d.file || ''), line: Number(d.line) || 0,
  confidence: String(d.confidence || ''), crossCommunity: Boolean(d.crossCommunity),
});

/** Файлы, где namespace-вызов ищется (JS/TS); Python граф Graphify связывает сам. */
const NS_CALL_EXT = /\.(?:m?[jt]sx?|cjs)$/;
const NS_IMPORT_RE = /import\s+\*\s+as\s+([A-Za-z_$][\w$]*)\s+from\s+['"]([^'"]+)['"]/g;
const NS_REQUIRE_RE = /(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*require\(\s*['"]([^'"]+)['"]\s*\)/g;
/** Лимит импортёров на символ: фолбэк не должен превращать blast в обход репозитория. */
export const NS_IMPORTERS_MAX = 50;

/** Совпадает ли относительный спецификатор импорта из `importer` с файлом `target`. */
function specifierHits(importer, spec, target) {
  if (!spec.startsWith('.')) return false;
  const base = posix.normalize(posix.join(posix.dirname(importer), spec));
  const strip = (p) => p.replace(/\.(?:m?[jt]sx?|cjs)$/, '');
  const t = strip(target);
  return strip(base) === t || base === t || `${strip(base)}/index` === t;
}

/**
 * Вызовы `m.symbol(` в тексте файла `importer`, где `m` — namespace-алиас файла `target`
 * (`import * as m from './target'`, `const m = require('./target')`). BLV-009: Graphify такие
 * вызовы с функцией не связывает, хотя и импорт, и вызов прочитаны из кода буквально.
 * @returns {number[]} номера строк вызова (с 1)
 */
export function findNamespaceCalls(text, importer, target, symbol) {
  return runRust('namespaceCalls', {
    text: String(text || ''), importer: String(importer || ''), target: String(target || ''), symbol: String(symbol || ''),
  }) ?? findNamespaceCallsJs(text, importer, target, symbol);
}

function findNamespaceCallsJs(text, importer, target, symbol) {
  const name = String(symbol || '');
  if (!/^[A-Za-z_$][\w$]*$/.test(name) || !NS_CALL_EXT.test(String(importer || ''))) return [];
  const src = String(text || '');
  const aliases = new Set();
  for (const re of [NS_IMPORT_RE, NS_REQUIRE_RE]) {
    re.lastIndex = 0;
    for (const m of src.matchAll(re)) if (specifierHits(importer, m[2], target)) aliases.add(m[1]);
  }
  if (!aliases.size) return [];
  const esc = (x) => x.replace(/\$/g, '\\$');
  const call = new RegExp(`(^|[^\\w$.])(?:${[...aliases].map(esc).join('|')})\\.${esc(name)}\\s*\\(`);
  const out = [];
  src.split('\n').forEach((line, i) => { if (call.test(line)) out.push(i + 1); });
  return out;
}

/** Расширения, из которых collectBlastSymbols берёт символы (`a/b.py` → `py`). */
const BLAST_SOURCE_RE = new RegExp(`\\.(?:${BLAST_PATH_EXTS.join('|')})$`, 'i');
/** Сколько изменённых файлов вне графа читать на прогон: дальше — прежнее поведение. */
export const OUTSIDE_GRAPH_FILES_MAX = 20;

/**
 * Объявлен ли `symbol` в тексте файла: `def`/`function`/`class`/`const`/… (Python, JS/TS,
 * Go, Rust). Нужно, чтобы отличить символ файла, которого нет в графе, от реэкспорта
 * (`export { foo } from './bar'`), где узел `foo` в чужом файле — законный seed.
 */
export function definesSymbol(text, symbol) {
  return runRust('definesSymbol', { text: String(text || ''), symbol: String(symbol || '') }) ?? definesSymbolJs(text, symbol);
}

function definesSymbolJs(text, symbol) {
  const name = String(symbol || '');
  if (!/^[A-Za-z_$][\w$]*$/.test(name)) return false;
  const esc = name.replace(/\$/g, '\\$');
  const decl = new RegExp(
    `(?:^|[^\\w$.])(?:def|function\\*?|class|const|let|var|type|interface|enum|fn|func|struct|trait)\\s+${esc}(?![\\w$])`,
    'm',
  );
  return decl.test(String(text || ''));
}

/**
 * Уникальный узел по query — зеркало graphify `resolve_seed` (без path/contains).
 * Омонимы → null: лучше без enrichment, чем чужой seed.
 */
export function resolveUniqueNode(index, query) {
  if (!index || !query) return null;
  const r = runRust('resolveNode', { graph: graphPayload(index), query: String(query) });
  return r === null ? resolveUniqueNodeJs(index, query) : index.nodes.filter(hasId)[r.at] ?? null;
}

function resolveUniqueNodeJs(index, query) {
  if (!index || !query) return null;
  const q = String(query);
  if (index.byId.has(q)) return index.byId.get(q);

  const exact = index.byExactLabel.get(q.toLowerCase()) || [];
  if (exact.length === 1) return exact[0];
  if (exact.length > 1) return null;

  const bare = index.byBareLabel.get(bareLabel(q).toLowerCase()) || [];
  if (bare.length === 1) return bare[0];
  return null;
}

/** Caller: unique label, иначе label+file, иначе единственный узел файла. */
function resolveCallerNode(index, dep) {
  if (!index) return null;
  const file = String(dep.file || '');
  const exact = dep.label ? (index.byExactLabel.get(String(dep.label).toLowerCase()) || []) : [];
  if (exact.length === 1) return exact[0];
  if (exact.length > 1 && file) {
    const inFile = exact.filter((n) => String(n.source_file || '') === file);
    if (inFile.length === 1) return inFile[0];
  }

  const bare = dep.label ? (index.byBareLabel.get(bareLabel(dep.label).toLowerCase()) || []) : [];
  if (bare.length === 1) return bare[0];
  if (bare.length > 1 && file) {
    const inFile = bare.filter((n) => String(n.source_file || '') === file);
    if (inFile.length === 1) return inFile[0];
  }

  if (!file) return null;
  const byFile = [...index.byId.values()].filter((n) => String(n.source_file || '') === file);
  return byFile.length === 1 ? byFile[0] : null;
}

/**
 * Обогащает dep из affected confidence/community из graph.json.
 * Сопоставляет входящее ребро к seed по relation + (source_file | label).
 * Без уникального seed — не ставим community/confidence/god (омонимы).
 */
export function enrichAffectedDep(dep, seedQuery, index) {
  if (!index) return { ...dep };
  const fields = runRust('enrich', { graph: graphPayload(index), dep: depPayload(dep), seedQuery: String(seedQuery || '') });
  return fields === null ? enrichAffectedDepJs(dep, seedQuery, index) : { ...dep, ...fields };
}

function enrichAffectedDepJs(dep, seedQuery, index) {
  const out = { ...dep };
  if (!index) return out;

  const seed = resolveUniqueNodeJs(index, seedQuery);
  if (!seed) return out;

  out.seedCommunity = seed.community ?? null;
  out.seedCommunityName = seed.community_name || seed.community_label || null;

  const caller = resolveCallerNode(index, dep);
  if (caller) {
    out.community = caller.community ?? null;
    out.communityName = caller.community_name || caller.community_label || null;
    if (out.seedCommunity != null && out.community != null && out.seedCommunity !== out.community) {
      out.crossCommunity = true;
    }
  }

  const edges = index.inbound.get(String(seed.id)) || [];
  const fileNorm = String(dep.file || '');
  const labelNorm = bareLabel(dep.label).toLowerCase();
  let best = null;
  for (const e of edges) {
    if (dep.relation && String(e.relation || '') !== dep.relation) continue;
    const src = index.byId.get(String(e.source ?? ''));
    const srcFile = String(e.source_file || src?.source_file || '');
    const srcLabel = bareLabel(src?.label).toLowerCase();
    const fileMatch = srcFile === fileNorm;
    const labelMatch = srcLabel && srcLabel === labelNorm;
    if (!fileMatch && !labelMatch) continue;
    if (!best || confRank(e.confidence) > confRank(best.confidence)) best = e;
  }
  if (best) {
    const conf = String(best.confidence || 'EXTRACTED').toUpperCase();
    out.confidence = conf;
    if (best.confidence_score != null) out.confidenceScore = Number(best.confidence_score);
  }

  // god-nodes: только exact label uniquely resolved seed (не bare — иначе create()
  // помечался бы от омонима create в gods).
  if (index.gods.has(String(seed.label || '').toLowerCase())) {
    out.seedIsGodNode = true;
  }
  return out;
}

/** Одна зависимость в тексте blast-блока (совместимо с parseBlastDependents). */
export function formatDepEntry(d) {
  return runRust('formatDep', { dep: depPayload(d) }) ?? formatDepEntryJs(d);
}

function formatDepEntryJs(d) {
  const caller = d.label ? `\`${escapeMdFragment(d.label)}\` @ ` : '';
  const conf = d.confidence ? `[${escapeMdFragment(d.confidence)}]` : '';
  const cross = d.crossCommunity ? ' cross-community' : '';
  const file = escapeMdFragment(d.file);
  const relation = escapeMdFragment(d.relation || '');
  return `${caller}${file}:${d.line} [${relation}]${conf}${cross}`;
}

/**
 * @param {string} symbol
 * @param {object[]} deps
 * @param {{ godNodeThreshold: number, maxDepsPerSymbol: number }} limits
 * @param {{ seedIsGodNode?: boolean }} [opts]
 */
export function formatBlastBlock(symbol, deps, limits, opts = {}) {
  return runRust('formatBlock', {
    symbol: String(symbol || ''), deps: deps.map(depPayload), limits: limitsPayload(limits), seedIsGodNode: opts.seedIsGodNode === true,
  }) ?? formatBlastBlockJs(symbol, deps, limits, opts);
}

function formatBlastBlockJs(symbol, deps, limits, opts = {}) {
  const seedGod = opts.seedIsGodNode === true;
  const god = (deps.length >= limits.godNodeThreshold || seedGod)
    ? ' ⚠️ god-node (high regression risk)' : '';
  const shown = deps.slice(0, limits.maxDepsPerSymbol).map(formatDepEntryJs).join(', ');
  const more = deps.length > limits.maxDepsPerSymbol
    ? ` … (+${deps.length - limits.maxDepsPerSymbol})` : '';
  return `- \`${escapeMdFragment(symbol)}\` → ${deps.length} dependents outside the diff${god}: ${shown}${more}`;
}

/** Dedup по file: предпочитаем EXTRACTED, затем более конкретный label. */
export function dedupeDepsByFile(deps, { dropAmbiguous = true } = {}) {
  const kept = runRust('dedupe', { deps: deps.map(depPayload), dropAmbiguous: Boolean(dropAmbiguous) });
  return kept === null ? dedupeDepsByFileJs(deps, { dropAmbiguous }) : kept.map((i) => deps[i]);
}

function dedupeDepsByFileJs(deps, { dropAmbiguous = true } = {}) {
  const best = new Map();
  for (const d of deps) {
    const conf = String(d.confidence || '').toUpperCase();
    if (dropAmbiguous && conf === 'AMBIGUOUS') continue;
    const prev = best.get(d.file);
    if (!prev) { best.set(d.file, d); continue; }
    const betterConf = confRank(d.confidence) > confRank(prev.confidence);
    const sameConf = confRank(d.confidence) === confRank(prev.confidence);
    const betterLabel = sameConf && d.label && (!prev.label || d.label.length > prev.label.length);
    if (betterConf || betterLabel) best.set(d.file, d);
  }
  return [...best.values()];
}

/** Каталог для `git -C`: абсолютный путь без управляющих символов. */
function safeGitCwd(graphPath) {
  const raw = String(graphPath || '.').trim();
  if (!raw || /[\0\r\n]/.test(raw)) return process.cwd();
  try {
    return resolve(dirname(raw));
  } catch {
    return process.cwd();
  }
}

/** Отчёт графа и HEAD репозитория; null — что-то из них не прочиталось. */
async function readGraphFreshness(g, { execFileP: exec, readFile }) {
  try {
    // git -C от каталога графа: CWD процесса может быть не корнем репо.
    const gitCwd = safeGitCwd(g.graph || g.report);
    const [report, head] = await Promise.all([
      readFile(g.report, 'utf8'),
      exec('git', ['-C', gitCwd, 'rev-parse', 'HEAD'], { timeout: 5_000, maxBuffer: 1024 }),
    ]);
    return { report: String(report), head: String(head.stdout) };
  } catch {
    return null;
  }
}

function graphFreshnessJs(input) {
  if (!input) return { fresh: null, status: 'unknown', reason: 'graph_freshness_unknown' };
  const built = input.report.match(/Built from commit:\s*`?([0-9a-f]{7,40})`?/i)?.[1];
  if (!built) return { fresh: null, status: 'unknown', reason: 'graph_build_commit_unknown' };
  return input.head.trim().startsWith(built)
    ? { fresh: true, status: 'fresh' }
    : { fresh: false, status: 'stale', reason: 'graph_stale' };
}

async function loadGraphEnrichment(g, { readFile }) {
  try {
    const raw = JSON.parse(await readFile(g.graph, 'utf8'));
    let analysis = null;
    try {
      const analysisPath = join(dirname(g.graph), '.graphify_analysis.json');
      analysis = JSON.parse(await readFile(analysisPath, 'utf8'));
    } catch { /* analysis optional */ }
    return buildGraphIndex(raw, analysis);
  } catch {
    return null;
  }
}

/** Сколько неразрешённых символов писать в метрики плана (наблюдаемость, не отчёт). */
const UNRESOLVED_LOG_MAX = 30;
/** Длина имени в записи; длиннее — обрезается с `truncated: true` и исходной `length`. */
const UNRESOLVED_NAME_MAX = 120;

const QUERY_FAILURE_REASONS = ['graphify_unavailable', 'graphify_timeout', 'graphify_error'];

/**
 * Причина, по которой blast-radius НЕ посчитан (инфра-сбой), или null.
 * Для `REVIEW_BLAST_REQUIRED=1`: отличает «граф есть, зависимых нет» от «графа нет».
 * Устаревший граф и неразрешённые символы — не сбой: blast посчитан, хоть и неполно.
 * Клиент старого API (`client_did_not_report`) метрик не даёт — судить не о чем, null.
 * @param {object} metrics — `metrics` из `buildBlastRadius`
 * @returns {string|null}
 */
export function blastUnavailableReason(metrics) {
  if (!metrics) return null;
  let r = null;
  try {
    r = runRust('unavailableReason', { metrics });
  } catch (error) {
    // Это решение о блокировке: упавший мост не должен оборвать прогон мимо него.
    if (error?.rustTimeout) throw error;
  }
  return r === null ? blastUnavailableReasonJs(metrics) : r.reason;
}

function blastUnavailableReasonJs(metrics) {
  if (!metrics || metrics.skip_reason === 'client_did_not_report') return null;
  if (metrics.graph_status === 'missing') return 'graph_missing';
  const reasons = metrics.skip_reasons || {};
  if (reasons.graph_enrichment_unavailable) return 'graph_unreadable';
  const total = Number(metrics.symbols_total) || 0;
  const failed = QUERY_FAILURE_REASONS.reduce((n, r) => n + (Number(reasons[r]) || 0), 0);
  if (total > 0 && failed >= total) {
    return QUERY_FAILURE_REASONS.find((r) => reasons[r]) || 'graphify_error';
  }
  return null;
}

/** Узел изменённого символа: по query (id после разрешения омонима) или однозначному имени. */
function seedNode(index, query, symbol, changed) {
  if (!index) return null;
  const direct = resolveUniqueNodeJs(index, query);
  if (direct) return direct;
  const own = (index.byBareLabel.get(bareLabel(symbol).toLowerCase()) || [])
    .filter((n) => changed?.has(String(n.source_file || '')));
  return own.length === 1 ? own[0] : null;
}

/**
 * Почему символ не разрешён — для разбора остатка `symbol_unresolved` (PLAT-084).
 * `kind` — по индексу графа, если он загружен: `ambiguous` — имя у ≥ 2 узлов, в файлах PR
 * их `in_pr`; при `in_pr` ≥ 1 был повтор по id каждого (`retried_id`, через запятую), и
 * graphify отверг все; `not_found` — узла с таким именем нет (тип, поле, метод объекта);
 * `outside_graph` (ставит `affected`) — символ объявлен в файле PR, которого нет в графе,
 * `files` — эти файлы; `unique_in_index` — узел один,
 * но graphify его не принял (расхождение сопоставления имён). Без индекса — по ответу CLI.
 * `reply` — что ответил graphify, отдельно от вывода по индексу.
 */
function unresolvedDetail(stdout, symbol, index, changed, query) {
  const reply = AMBIGUOUS_REPLY_RE.test(stdout) ? 'ambiguous'
    : UNIQUE_MISS_RE.test(stdout) ? 'no_unique_match' : 'no_node';
  const retried = query !== symbol ? { retried_id: String(query) } : {};
  if (!index) {
    // Омоним с 0.9.111 узнаётся по `Ambiguous:`; `No unique node match` там значит «нет узла».
    // На 0.9.99 тот же ответ покрывал и омоним — без индекса их не различить.
    const kind = reply === 'ambiguous' ? 'ambiguous' : 'not_found';
    return { kind, reply, candidates: null, in_pr: null, ...retried };
  }
  const nodes = index.byBareLabel.get(bareLabel(symbol).toLowerCase()) || [];
  const kind = nodes.length >= 2 ? 'ambiguous' : nodes.length === 0 ? 'not_found' : 'unique_in_index';
  const inPr = changed ? nodes.filter((n) => changed.has(String(n.source_file || ''))).length : null;
  return { kind, reply, candidates: nodes.length, in_pr: inPr, ...retried };
}

/** Узлы с именем символа в файлах PR — изменённые этим PR определения. */
function ownNodes(index, symbol, changed) {
  if (!index || !changed?.size) return [];
  return (index.byBareLabel.get(bareLabel(symbol).toLowerCase()) || [])
    .filter((n) => changed.has(String(n.source_file || '')));
}

/** Импортёры файла символа по рёбрам графа, кроме файлов PR: в них ищутся вызовы `m.S(`. */
function namespaceImporters(index, seed, changed) {
  const target = String(seed?.source_file || '');
  if (!index?.fileNodeByPath || !NS_CALL_EXT.test(target)) return [];
  const fileNode = index.fileNodeByPath.get(target);
  if (!fileNode) return [];
  const importers = new Set();
  for (const e of index.inbound.get(String(fileNode.id)) || []) {
    if (!/^imports(_from)?$/.test(String(e.relation || ''))) continue;
    const src = index.byId.get(String(e.source ?? ''));
    const file = String(e.source_file || src?.source_file || '');
    if (file && file !== target && !changed?.has(file)) importers.add(file);
  }
  return [...importers].slice(0, NS_IMPORTERS_MAX);
}

/**
 * Зависимые через namespace-импорт (BLV-009): в каждом импортёре — строки `m.S(`.
 * Confidence EXTRACTED: и импорт, и вызов прочитаны буквально.
 */
function namespaceDeps(seed, symbol, index, changed, texts) {
  const out = [];
  for (const file of namespaceImporters(index, seed, changed)) {
    if (!Object.hasOwn(texts, file)) continue;
    for (const line of findNamespaceCallsJs(texts[file], file, String(seed.source_file), bareLabel(symbol))) {
      const raw = { label: posix.basename(file), relation: 'calls', file, line };
      out.push({ ...enrichAffectedDepJs(raw, String(seed.id), index), confidence: 'EXTRACTED', via: 'namespace-import' });
    }
  }
  return out;
}

/**
 * Изменённые файлы-исходники, которых нет в графе: graphify их не индексировал (каталог вне корня
 * графа, язык без экстрактора). Без индекса судить не о чем — [].
 */
function outsideGraphPaths(index, changed) {
  if (!index?.indexedFiles || !changed?.size) return [];
  return [...changed].filter((p) => BLAST_SOURCE_RE.test(p) && !index.indexedFiles.has(p)).slice(0, OUTSIDE_GRAPH_FILES_MAX);
}

/**
 * Что спросить и прочитать до сборки. По символам: `own` — id его узлов в файлах PR, ими
 * повторяется запрос омонима; `importers` — для каждого возможного запроса файлы, где искать
 * namespace-вызовы.
 * @returns {{ outsidePaths: string[], symbols: Array<{ own: string[], importers: Record<string, string[]> }> }}
 */
function planQueries(index, symbols, changed) {
  if (!index || !symbols.length) return { outsidePaths: [], symbols: symbols.map(() => ({ own: [], importers: {} })) };
  return runRust('plan', { graph: graphPayload(index), symbols: symbols.map(String), changedPaths: [...(changed || [])] })
    ?? planQueriesJs(index, symbols, changed);
}

function planQueriesJs(index, symbols, changed) {
  return {
    outsidePaths: outsideGraphPaths(index, changed),
    symbols: symbols.map((symbol) => {
      const own = ownNodes(index, symbol, changed).map((n) => String(n.id));
      const importers = {};
      for (const query of [symbol, ...own]) {
        const files = namespaceImporters(index, seedNode(index, query, symbol, changed), changed);
        if (files.length) importers[query] = files;
      }
      return { own, importers };
    }),
  };
}

/** Для каждого символа — прочитанные файлы вне графа, где он объявлен. */
function outsideDefinitions(files, symbols) {
  if (!files.length) return symbols.map(() => []);
  return runRust('outsideDefinitions', { files: files.map((f) => [f.path, f.text]), symbols: symbols.map(String) })
    ?? symbols.map((s) => files.filter((f) => definesSymbolJs(f.text, bareLabel(s))).map((f) => f.path));
}

/** Итог по одному символу: `answer` — что ответил graphify, `texts` — прочитанные импортёры. */
function symbolOutcomeJs({ symbol, error, outside, replies: pairs = [] }, { index, changed, texts, dropAmbiguous }) {
  if (error) return { symbol, status: 'error', reason: error, deps: [] };
  if (outside) {
    const candidates = (index.byBareLabel.get(bareLabel(symbol).toLowerCase()) || []).length;
    return { symbol, status: 'skipped', reason: 'symbol_outside_graph', deps: [],
      unresolved: { kind: 'outside_graph', reply: null, candidates, in_pr: 0, files: outside.slice(0, 5) } };
  }
  const queries = pairs.map(([query]) => query);
  const replies = pairs.map(([, reply]) => reply);
  const deps = [];
  replies.forEach((stdout, i) => {
    if (UNRESOLVED_REPLY_RE.test(stdout)) return;
    for (const line of stdout.split('\n')) {
      const m = line.match(AFFECTED_LINE_RE);
      if (!m) continue;
      const raw = { label: m[1], relation: m[2], file: m[3], line: Number(m[4]) };
      deps.push(enrichAffectedDepJs(raw, queries[i], index));
    }
  });
  // Фолбэк BLV-009 — и когда graphify зависимых не нашёл: вызов через namespace-импорт
  // в графе отсутствует, поэтому «нет зависимых» здесь не значит, что их нет.
  for (const q of queries) {
    const ns = namespaceDeps(seedNode(index, q, symbol, changed), symbol, index, changed, texts);
    deps.push(...ns.filter((d) => !deps.some((x) => x.file === d.file)));
  }
  if (!deps.length) {
    // Хоть один запрос не разрешён — символ не разрешён: «зависимых нет» по одной копии
    // омонима не доказывает того же для другой, которую graphify не нашёл.
    const miss = replies.filter((r) => UNRESOLVED_REPLY_RE.test(r));
    if (miss.length) {
      const retried = queries.length === 1 ? queries[0] : queries.join(',');
      return { symbol, status: 'unresolved', reason: 'symbol_unresolved', deps: [],
        unresolved: unresolvedDetail(miss[miss.length - 1], symbol, index, changed, retried) };
    }
    if (replies.some((r) => /No affected nodes found/.test(r))) {
      return { symbol, status: 'resolved', reason: 'no_dependents', deps: [] };
    }
  }
  const uniqueDeps = dedupeDepsByFileJs(deps, { dropAmbiguous });
  if (!uniqueDeps.length) {
    const reason = deps.length ? 'ambiguous_only' : 'graphify_unparsed_output';
    return { symbol, status: deps.length ? 'resolved' : 'unknown', reason, deps: [] };
  }
  const seedIsGodNode = uniqueDeps.some((d) => d.seedIsGodNode);
  for (const d of uniqueDeps) delete d.seedIsGodNode;
  return { symbol, status: 'resolved', deps: uniqueDeps, seedIsGodNode };
}

/** Блоки и метрики по ответам graphify. */
function assembleBlast(answers, { index, changed, texts, dropAmbiguous, freshness, limits }) {
  return runRust('assemble', {
    graph: answers.length ? graphPayload(index) : index && { nodes: [], links: [], gods: [] },
    answers, changedPaths: [...(changed || [])], texts, dropAmbiguous, freshness, limits: limitsPayload(limits),
  }) ?? assembleBlastJs(answers, { index, changed, texts, dropAmbiguous, freshness, limits });
}

function assembleBlastJs(answers, { index, changed, texts, dropAmbiguous, freshness: read, limits }) {
  const freshness = graphFreshnessJs(read);
  const affectedResults = answers.map((a) => symbolOutcomeJs(a, { index, changed, texts, dropAmbiguous }));
  const skipReasons = {};
  if (freshness.reason) addReason(skipReasons, freshness.reason);
  if (answers.length === 0) addReason(skipReasons, 'no_symbols_in_diff');
  if (!index) addReason(skipReasons, 'graph_enrichment_unavailable');

  let symbolsResolved = 0;
  let affectedNonempty = 0;
  let crossCommunity = 0;
  const confidence = { EXTRACTED: 0, INFERRED: 0, AMBIGUOUS: 0, unknown: 0 };
  const affectedFiles = new Set();

  const unresolvedSymbols = [];
  const blocks = affectedResults.map(({ symbol, status, reason, deps, seedIsGodNode, unresolved }) => {
    if (status === 'resolved') symbolsResolved++;
    if (unresolved && unresolvedSymbols.length < UNRESOLVED_LOG_MAX) {
      const name = String(symbol);
      unresolvedSymbols.push({
        symbol: name.slice(0, UNRESOLVED_NAME_MAX),
        ...(name.length > UNRESOLVED_NAME_MAX ? { truncated: true, length: name.length } : {}),
        ...unresolved,
      });
    }
    if (reason) addReason(skipReasons, reason);
    if (!deps.length) return null;
    affectedNonempty++;
    for (const d of deps) {
      affectedFiles.add(d.file);
      const c = String(d.confidence || 'unknown').toUpperCase();
      if (c in confidence) confidence[c]++;
      else confidence.unknown++;
      if (d.crossCommunity) crossCommunity++;
    }
    return formatBlastBlockJs(symbol, deps, limits, { seedIsGodNode });
  });
  const reasons = Object.keys(skipReasons);
  return {
    blocks: blocks.filter(Boolean),
    metrics: {
      symbols_total: answers.length,
      symbols_resolved: symbolsResolved,
      affected_nonempty: affectedNonempty,
      graph_fresh: freshness.fresh,
      graph_status: freshness.status,
      skip_reason: reasons.length === 0 ? 'none' : reasons.length === 1 ? reasons[0] : 'mixed',
      skip_reasons: skipReasons,
      affected_files: [...affectedFiles].sort(),
      confidence,
      cross_community: crossCommunity,
      // Имена неразрешённых символов: без них остаток symbol_unresolved не разобрать.
      unresolved_symbols: unresolvedSymbols,
    },
  };
}

export function createGraphifyClient(cfg, deps = {}) {
  const { graphify: g, limits } = cfg;
  const exec = deps.execFileP ?? execFileP;
  const readFile = deps.readFile ?? readFileDefault;
  const accessFile = deps.access ?? access;
  const depth = Math.max(1, Number(g.depth) || 2);
  const dropAmbiguous = g.dropAmbiguous !== false;

  /** Прочитанные файлы `{ path, text }`; удалённые, нечитаемые и слишком большие пропускаются. */
  async function readTexts(paths) {
    const out = [];
    for (const path of paths) {
      try {
        const text = String(await readFile(path, 'utf8'));
        if (text.length <= MAX_TEXT_CHARS) out.push({ path, text });
      } catch { /* удалён/нечитаем */ }
    }
    return out;
  }

  /** Ответ `graphify affected`. Порядок аргументов фиксирован CLI: `affected <query> [--graph] [--depth]`. */
  async function runAffected(query) {
    try {
      // execFile без shell — символ с `-` не флаг.
      return String((await exec(g.bin, ['affected', String(query ?? ''), '--graph', g.graph, '--depth', String(depth)], {
        timeout: 20_000, maxBuffer: 4 * 1024 * 1024,
      })).stdout);
    } catch (error) {
      const reply = replyFromExitError(error);
      if (reply === null) throw error;
      return reply;
    }
  }

  /** Запросы graphify по символу: `{ symbol, replies: [[запрос, ответ]] }`, `outside` или `error`. */
  async function askSymbol(symbol, own, outside) {
    // PLAT-084: символ объявлен в файле PR, которого в графе нет, и своего узла у него нет.
    // По одному имени graphify найдёт чужой узел (или скажет Ambiguous по подстроке):
    // blast чужого seed хуже пустого, а «не разрешён» прятал бы настоящую причину.
    if (!own.length && outside.length) return { symbol, outside };
    try {
      const first = await runAffected(symbol);
      // Омоним (`update_status` в четырёх сервисах): изменённый символ — тот, чей файл в PR.
      // Спрашиваем по id каждого такого узла (graphify принимает id как query) и объединяем
      // зависимых: все они — определения, изменённые этим PR. Ни одного узла в PR — по-прежнему
      // не разрешён: чужой seed хуже пустого blast.
      if (!UNRESOLVED_REPLY_RE.test(first) || !own.length) return { symbol, replies: [[symbol, first]] };
      // Сбой одного запроса не отменяет ответы по остальным узлам; упали все — сбой символа.
      const replies = [];
      let firstError = null;
      for (const id of own) {
        try { replies.push([id, await runAffected(id)]); } catch (error) { firstError ??= error; }
      }
      if (!replies.length) throw firstError;
      return { symbol, replies };
    } catch (error) {
      return { symbol, error: queryErrorReason(error) };
    }
  }

  /** @param {{ changedPaths?: string[] }} [opts] — пути PR: по ним разрешаются омонимы */
  async function buildBlastRadius(symbols, { changedPaths = null } = {}) {
    const changed = changedPaths?.length ? new Set(changedPaths) : null;
    try {
      await accessFile(g.graph, constants.R_OK);
    } catch {
      return emptyMetrics(symbols, {
        graph_status: 'missing',
        skip_reasons: { graph_missing: 1 },
      });
    }

    const [freshness, index] = await Promise.all([
      readGraphFreshness(g, { execFileP: exec, readFile }),
      loadGraphEnrichment(g, { readFile }),
    ]);
    // `graphIndex` — индекс уже прочитанного graph.json для карточек символов (RFC 14): второй раз
    // граф с диска не читаем. null, если обогащение не загрузилось.
    try {
      return { graphIndex: index, ...await queryBlast(symbols, { index, changed, freshness }) };
    } catch (error) {
      // Зависший мост решает pipeline (REVIEW_LLM_REQUIRED). Упавший — как сбой graphify по всем
      // символам: ревью идёт без blast, а при REVIEW_BLAST_REQUIRED=1 гейт блокирует.
      if (error?.rustTimeout) throw error;
      console.error(`[graphify] разбор blast-radius упал: ${String(error?.message || error).slice(0, 500)}`);
      return { graphIndex: index, ...emptyMetrics(symbols, {
        graph_status: 'unknown',
        skip_reasons: { graphify_error: Math.max(1, symbols.length) },
      }) };
    }
  }

  /** Опрос graphify по символам и сборка блоков. */
  async function queryBlast(symbols, { index, changed, freshness }) {
    const plan = planQueries(index, symbols, changed);
    const outside = outsideDefinitions(await readTexts(plan.outsidePaths), symbols);
    const texts = {};
    const answers = await mapLimit(symbols.map((symbol, i) => [symbol, i]), limits.concurrency, async ([symbol, i]) => {
      const { own, importers } = plan.symbols[i];
      const answer = await askSymbol(symbol, own, outside[i]);
      const files = (answer.replies || []).flatMap(([query]) => (Object.hasOwn(importers, query) ? importers[query] : []));
      const unread = [...new Set(files)].filter((path) => !Object.hasOwn(texts, path));
      // Мосту нужны только файлы, где вызов вообще возможен.
      for (const { path, text } of await readTexts(unread)) if (text.includes(`.${bareLabel(symbol)}`)) texts[path] = text;
      return answer;
    });
    return assembleBlast(answers, { index, changed, texts, dropAmbiguous, freshness, limits });
  }

  return { buildBlastRadius };
}
