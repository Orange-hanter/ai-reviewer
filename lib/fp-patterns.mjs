/**
 * FP-паттерны из JSONL (R8 → filter): загрузка, кэш и матчинг.
 *
 * Разбор и матчинг — Rust (rust/src/fp_patterns.rs, мост rust/src/bin/fp_filter.rs) в диалекте JS
 * RegExp. Чтение файла и кэш — здесь. Функции `*Js` — копия для запуска без бинаря (RFC 20),
 * сверка — rust/parity/gate-modules.parity.mjs.
 */

import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { rustModule } from './rust-bin.mjs';
import { getInputSource, readInputText } from './trusted-input.mjs';

const __dir = dirname(fileURLToPath(import.meta.url));
export const DEFAULT_FP_PATTERNS_PATH = resolve(__dir, '../feedback/fp-patterns.jsonl');
export const MAX_FP_REGEX_LENGTH = 512;

const runRust = rustModule('fp_filter');

/** @typedef {{ id: string, regex: RegExp, requiresPath?: RegExp, matchChangedBasename?: boolean }} FpPattern */

export function isSafeRegexSource(source) {
  const s = String(source || '');
  if (!s || s.length > MAX_FP_REGEX_LENGTH) return false;
  if (/\(\?[^)]*[+*][^)]*\)[+*]/.test(s)) return false;
  return true;
}

/** @returns {FpPattern[]} */
export function parseFpPatternsText(text) {
  const rows = runRust('parsePatterns', { text: String(text || '') });
  if (rows === null) return parseFpPatternsTextJs(text);
  return rows.map((row) => ({
    ...row,
    regex: new RegExp(row.regex, 'i'),
    requiresPath: row.requiresPath === null ? null : new RegExp(row.requiresPath, 'i'),
  }));
}

/** Паттерны в форме моста: RegExp — исходником и флагами. */
export function fpPatternsToJson(patterns) {
  const re = (r) => ({ source: r.source, flags: r.flags });
  return patterns.map((p) => ({
    id: p.id, regex: re(p.regex), requiresPath: p.requiresPath ? re(p.requiresPath) : null,
    matchChangedBasename: Boolean(p.matchChangedBasename),
  }));
}

function parseFpPatternsTextJs(text) {
  const patterns = [];
  for (const line of String(text || '').split('\n')) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith('#')) continue;
    let row;
    try {
      row = JSON.parse(trimmed);
    } catch {
      continue;
    }
    if (!row?.id || !row?.regex || !isSafeRegexSource(row.regex)) continue;
    const req = row.requiresPath;
    if (req && !isSafeRegexSource(req)) continue;
    try {
      patterns.push({
        id: String(row.id),
        regex: new RegExp(row.regex, 'i'),
        requiresPath: req ? new RegExp(req, 'i') : null,
        matchChangedBasename: Boolean(row.matchChangedBasename),
      });
    } catch {
      /* skip invalid regex */
    }
  }
  return patterns;
}

export function loadFpPatternsSync(file = DEFAULT_FP_PATTERNS_PATH) {
  for (const path of [file, DEFAULT_FP_PATTERNS_PATH]) {
    try {
      // При REVIEW_PROFILE_TRUSTED=1 файл профиля читается из base: FP-паттерн из PR снимал
      // бы находки (в т.ч. блокирующие) того же PR. Нет в base — стартовый набор пакета.
      const parsed = parseFpPatternsText(readInputText(path));
      if (parsed.length) return parsed;
    } catch {
      /* try fallback path */
    }
  }
  return [];
}

let cachedPatterns = null;
let cachedPath = null;
let cachedKey = null;

export function getFpPatterns(file = DEFAULT_FP_PATTERNS_PATH) {
  // Ключ кэша — и источник входа: тот же путь из base и из рабочего дерева — разные файлы.
  const key = `${getInputSource().sha}\0${file}`;
  if (cachedPatterns && cachedKey === key) return cachedPatterns;
  cachedPatterns = loadFpPatternsSync(file);
  cachedPath = file;
  cachedKey = key;
  return cachedPatterns;
}

/** @param {string} [patternsFile] */
export function resetFpPatternsCache(patternsFile) {
  if (patternsFile === undefined || patternsFile === cachedPath) {
    cachedPatterns = null;
    cachedPath = null;
    cachedKey = null;
  }
}

/**
 * @param {FpPattern[]} patterns
 * @returns {string|null} id первого сработавшего паттерна
 */
export function matchFpPatterns(text, changedPaths, patterns) {
  const r = runRust('matchPatterns', {
    text: String(text), changedPaths: changedPaths || [], patterns: fpPatternsToJson(patterns),
  });
  return r === null ? matchFpPatternsJs(text, changedPaths, patterns) : r.id;
}

function matchFpPatternsJs(text, changedPaths, patterns) {
  const paths = changedPaths || [];
  for (const p of patterns) {
    if (!p.regex.test(text)) continue;
    if (p.requiresPath) {
      const hit = paths.some((path) => p.requiresPath.test(path));
      if (!hit) continue;
    }
    if (p.matchChangedBasename) {
      let basenameHit = false;
      for (const path of paths) {
        const b = path.split('/').pop();
        if (b && text.includes(b)) {
          basenameHit = true;
          break;
        }
      }
      if (!basenameHit) continue;
    }
    return p.id;
  }
  return null;
}
