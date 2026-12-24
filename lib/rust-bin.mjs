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
 * Переменные AI_REVIEWER_<MOD>_BIN и AI_REVIEWER_<MOD>_FORCE_JS по-прежнему читает каждая
 * обёртка — они главнее этого поиска.
 */
import { execFileSync } from 'node:child_process';
import { existsSync } from 'node:fs';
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
    if (existsSync(p)) return p;
  }
  return join(RUST_DIR, 'target/debug', name);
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
  for (let attempt = 1; ; attempt += 1) {
    try {
      return execFileSync(bin, [], {
        input,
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
