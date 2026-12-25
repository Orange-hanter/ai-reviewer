/**
 * Где искать Rust-бинари по умолчанию (RFC 20, доставка потребителю).
 *
 * Каталоги по порядку, побеждает первый, где бинарь есть:
 *   1. AI_REVIEWER_RUST_BIN_DIR — явный каталог (override целиком);
 *   2. rust/target/debug — сборка разработчика и CI движка (`cargo build`);
 *   3. rust/target/release — `cargo build --release`;
 *   4. rust/bin — готовые бинари из релиза: шаблон CI потребителя скачивает архив
 *      `ai-reviewer-bins-<target>.tar.gz` по тому же тегу, что и движок, и распаковывает сюда.
 *
 * Собранный локально бинарь стоит раньше скачанного: у разработчика `rust/bin` появляется
 * только руками, и тогда свежая сборка не должна прятаться за старым архивом.
 *
 * Ничего не нашлось — возвращаем путь в rust/target/debug: обёртки модулей проверяют
 * existsSync сами и уходят на deprecated JS-копию, а сообщения parity-скриптов и тестов
 * («нет rust/target/debug/<mod>») остаются прежними.
 *
 * Бинарь старее своих исходников (обновили репозиторий, `cargo build` не повторили) работает по
 * старой логике и ничем себя не выдаёт — поэтому поиск предупреждает о нём в stderr, один раз за
 * процесс. Прогон не останавливаем: правка могла и не менять поведение.
 *
 * Переменные AI_REVIEWER_<MOD>_BIN и AI_REVIEWER_<MOD>_FORCE_JS по-прежнему читает каждая
 * обёртка — они главнее этого поиска.
 */
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { basename, resolve, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const RUST_DIR = resolve(dirname(fileURLToPath(import.meta.url)), '../rust');

/** Каталоги поиска в порядке приоритета (env читается на каждый вызов). */
export function rustBinDirs(env = process.env) {
  const dirs = [];
  const override = String(env.AI_REVIEWER_RUST_BIN_DIR || '').trim();
  if (override) dirs.push(resolve(override));
  dirs.push(join(RUST_DIR, 'target/debug'), join(RUST_DIR, 'target/release'), join(RUST_DIR, 'bin'));
  return dirs;
}

/** Путь к бинарю `name` по умолчанию: первый существующий, иначе путь в rust/target/debug. */
export function defaultRustBin(name, env = process.env) {
  for (const dir of rustBinDirs(env)) {
    const p = join(dir, name);
    if (existsSync(p)) {
      warnIfStale(p);
      return p;
    }
  }
  return join(RUST_DIR, 'target/debug', name);
}

const mtimes = new Map(); // исходники у бинарей общие: один stat на файл за процесс

function mtimeMs(path) {
  if (!mtimes.has(path)) mtimes.set(path, statSync(path, { throwIfNoEntry: false })?.mtimeMs ?? null);
  return mtimes.get(path);
}

/**
 * Исходник, который новее бинаря, или null. Список исходников — из `<bin>.d`, который cargo кладёт
 * рядом с бинарём; по mtime решает и сам cargo, поэтому после `cargo build` ответ всегда null.
 * Нет `.d` (архив релиза) или исходника нет на диске (дерево перенесли) — судить не по чему.
 */
export function newerRustSource(bin) {
  try {
    const built = statSync(bin).mtimeMs;
    const deps = readFileSync(`${bin}.d`, 'utf8').split('\n', 1)[0].replace(/^.*?: /, '');
    return deps.split(/(?<!\\)\s+/).filter(Boolean).map((d) => d.replaceAll('\\ ', ' '))
      .find((d) => mtimeMs(d) > built) ?? null;
  } catch {
    return null;
  }
}

let staleWarned = false;

function warnIfStale(bin) {
  if (staleWarned) return;
  const source = newerRustSource(bin);
  if (!source) return;
  staleWarned = true;
  const release = basename(dirname(bin)) === 'release' ? ' --release' : '';
  console.error(`[rust-bin] ВНИМАНИЕ: бинарь ${bin} старее исходника ${source} — движок работает по старой `
    + `логике; пересоберите: cargo build${release} --manifest-path ${join(RUST_DIR, 'Cargo.toml')}`);
}

/** Бюджет одного синхронного вызова: бинарь — чистая функция без сети, норма — миллисекунды. */
export const RUST_TIMEOUT_MS = 30_000;

function rustTimeoutMs(env = process.env) {
  const n = Number(env.AI_REVIEWER_RUST_TIMEOUT_MS);
  return Number.isInteger(n) && n > 0 ? n : RUST_TIMEOUT_MS;
}

/**
 * Синхронный вызов Rust-бинаря: `input` — JSON на stdin, ответ — stdout строкой.
 *
 * Таймаут обязателен (REL-001): execFileSync изредка зависает — бинарь ждёт EOF на stdin,
 * родитель ждёт его выхода, event loop стоит, и прогон висел часами. Воспроизведено на macOS
 * при входе 2 МБ и параллельных spawn: 1 раз на 10–20 тысяч вызовов. Вызов чистый, поэтому зависший повторяем один раз с записью в stderr. Второй
 * таймаут — исключение с `rustTimeout: true`: на JS-копию молча не уходим, исход решает
 * вызывающий по общему правилу движка.
 *
 * Прочие ошибки (exit ≠ 0, stderr с {"error"}) пробрасываются как есть: их разбирают обёртки.
 */
export function execRustBin(bin, input, { timeoutMs = rustTimeoutMs() } = {}) {
  const name = basename(bin);
  const text = replaceLoneSurrogates(input);
  for (let attempt = 1; ; attempt += 1) {
    try {
      return execFileSync(bin, [], {
        input: text,
        encoding: 'utf8',
        maxBuffer: 128 * 1024 * 1024,
        stdio: ['pipe', 'pipe', 'pipe'],
        timeout: timeoutMs,
        killSignal: 'SIGKILL',
      });
    } catch (e) {
      if (e?.code !== 'ETIMEDOUT') throw e;
      const what = `rust-бинарь ${name} не ответил за ${timeoutMs} мс`;
      if (attempt >= 2) {
        throw Object.assign(new Error(`${what} (попыток: ${attempt})`), { code: 'ETIMEDOUT', rustTimeout: true });
      }
      console.error(`[rust-bin] ${what} — повторяю`);
    }
  }
}

/**
 * Непарный суррогат в JSON (`\ud83d` — эмодзи, разрезанный `slice`) → U+FFFD: строка Rust его не
 * хранит, и разбор всего входа падал бы. Пары JSON.stringify пишет символами, поэтому любой
 * `\udXXX` во входе — непарный; экранированный обратный слэш перед `ud…` — обычный текст.
 */
function replaceLoneSurrogates(json) {
  if (typeof json !== 'string' || !/\\ud[89a-f]/.test(json)) return json;
  return json.replace(/\\(?:u(d[89a-f][0-9a-f]{2})|[^])/g, (m, unit) => (unit ? '\\ufffd' : m));
}

/**
 * Вызов бинаря-моста `name` (rust/src/bin/<name>.rs): `(op, args) => результат`, null — бинаря нет
 * и обёртка уходит на JS-копию. Бинарь есть, но упал — ошибка пробрасывается с его текстом.
 *
 * Окружение читается на каждый вызов: AI_REVIEWER_<NAME>_BIN — путь к бинарю,
 * AI_REVIEWER_<NAME>_FORCE_JS=1 — JS-копия.
 */
export function rustModule(name) {
  const env = `AI_REVIEWER_${name.toUpperCase()}`;
  const byDefault = defaultRustBin(name);
  return (op, args) => {
    if (process.env[`${env}_FORCE_JS`] === '1') return null;
    const bin = (process.env[`${env}_BIN`] || '').trim() || byDefault;
    if (!existsSync(bin)) return null;
    try {
      return JSON.parse(execRustBin(bin, JSON.stringify({ op, ...args })));
    } catch (error) {
      const domain = domainError(error?.stderr);
      if (domain === null) throw error;
      throw new Error(domain, { cause: error });
    }
  };
}

/** Текст из `{"error": "..."}`, который бинарь пишет последней строкой stderr; иначе null. */
function domainError(stderr) {
  try {
    const { error } = JSON.parse(String(stderr || '').trim().split('\n').at(-1));
    return typeof error === 'string' ? error : null;
  } catch {
    return null;
  }
}
