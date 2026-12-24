#!/usr/bin/env node
/**
 * Выбирает релиз, на котором CI-джоб consumer-binaries исполняет шаг шаблона потребителя.
 *
 * Релиз публикуется раньше своих ассетов: release-binaries собирает архивы несколько минут
 * после публикации. Push в main в это окно — не поломка доставки, поэтому берётся предыдущий
 * релиз с архивом. Релиз, у которого сборка завершилась (или не началась), а архива нет, —
 * поломка: джоб обязан быть красным, иначе потребитель молча остаётся на JS-копиях.
 *
 *   GH_TOKEN=… node test/helpers/pick-binaries-release.mjs linux-x64   # тег в stdout
 */
import { execFileSync } from 'node:child_process';

/** Сколько ждать появления прогона release-binaries после публикации релиза. */
export const RUN_START_GRACE_MS = 10 * 60_000;

function hasBinaries(release, target) {
  const name = `ai-reviewer-bins-${target}.tar.gz`;
  // state: ассет в процессе загрузки уже виден в списке, но ещё не скачивается.
  const uploaded = new Set(release.assets.filter((a) => a.state === 'uploaded').map((a) => a.name));
  return uploaded.has(name) && uploaded.has(`${name}.sha256`);
}

/**
 * @param {{latest: string, releases: object[], runs: object[], target: string, now?: number}} input
 *   releases и runs — ответы GitHub REST; runs — прогоны release-binaries (head_branch = тег).
 * @returns {{tag: string, building: string|null}} building — тег, чьи ассеты ещё собираются.
 */
export function pickBinariesRelease({ latest, releases, runs, target, now = Date.now() }) {
  const head = releases.find((r) => r.tag_name === latest);
  if (!head) throw new Error(`релиз ${latest} не найден в списке релизов`);
  if (hasBinaries(head, target)) return { tag: latest, building: null };

  const own = runs.filter((r) => r.head_branch === latest);
  const building = own.length
    ? own.some((r) => r.status !== 'completed')
    : now - Date.parse(head.published_at) < RUN_START_GRACE_MS;
  if (!building) {
    const why = own.length ? `release-binaries завершился (${own[0].conclusion})` : 'release-binaries не запускался';
    throw new Error(`у релиза ${latest} нет архива ${target} с .sha256: ${why}`);
  }
  const previous = releases.find((r) => r !== head && !r.draft && !r.prerelease && hasBinaries(r, target));
  if (!previous) throw new Error(`ассеты ${latest} ещё собираются, а другого релиза с архивом ${target} нет`);
  return { tag: previous.tag_name, building: latest };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const target = process.argv[2];
  if (!target) throw new Error('нужна платформа: pick-binaries-release.mjs linux-x64');
  const api = (path) => JSON.parse(execFileSync('gh', ['api', `repos/{owner}/{repo}/${path}`], {
    encoding: 'utf8', timeout: 60_000, maxBuffer: 64 * 1024 * 1024,
  }));
  // Прогоны — ДО релизов: сборка, завершившаяся между запросами, уже видна по ассетам.
  // Наоборот вышло бы «архива нет, прогон завершён» — ложный красный.
  const runs = api('actions/workflows/release-binaries.yml/runs?per_page=50').workflow_runs;
  const latest = api('releases/latest').tag_name;
  const releases = api('releases?per_page=30');
  const { tag, building } = pickBinariesRelease({ latest, releases, runs, target });
  if (building) console.error(`::notice::ассеты ${building} ещё собираются — проверяем шаг на ${tag}`);
  process.stdout.write(`${tag}\n`);
}
