// Рабочее дерево против головы PR (REL-015): на настоящих репозиториях git, без сети.
import './helpers/reference-profile.mjs';
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkoutHasHead, checkoutNote } from '../lib/checkout.mjs';

const ROOT = fileURLToPath(new URL('..', import.meta.url));
let tmp;
let repo;
const sha = {};
const ENV = {
  ...process.env, GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_SYSTEM: '/dev/null',
  GIT_AUTHOR_NAME: 't', GIT_AUTHOR_EMAIL: 't@t', GIT_COMMITTER_NAME: 't', GIT_COMMITTER_EMAIL: 't@t',
};
const git = (cwd, ...args) => execFileSync('git', args, { cwd, env: ENV, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();

before(() => {
  tmp = mkdtempSync(join(tmpdir(), 'checkout-'));
  repo = join(tmp, 'repo');
  git(tmp, 'init', '-q', '-b', 'main', 'repo');
  const commit = (file) => {
    writeFileSync(join(repo, file), file);
    git(repo, 'add', '.');
    git(repo, 'commit', '-q', '-m', file);
    return git(repo, 'rev-parse', 'HEAD');
  };
  commit('base');
  git(repo, 'checkout', '-q', '-b', 'pr');
  sha.head = commit('pr');
  git(repo, 'checkout', '-q', 'main');
  sha.main = commit('main');
  git(repo, 'checkout', '-q', '--detach');
  git(repo, 'merge', '-q', '--no-ff', '-m', 'merge', 'pr');
  sha.merge = git(repo, 'rev-parse', 'HEAD');
});
after(() => rmSync(tmp, { recursive: true, force: true }));

const at = (ref) => { git(repo, 'checkout', '-q', '--detach', ref); return checkoutHasHead(sha.head, { cwd: repo }); };

test('голова PR и merge-коммит PR — то дерево', async () => {
  assert.equal((await at(sha.head)).ok, true);
  assert.equal((await at(sha.merge)).ok, true);
});

test('main вместо PR — расхождение, заметка называет оба коммита', async () => {
  const state = await at(sha.main);
  assert.deepEqual(state, { ok: false, head: sha.main });
  const note = checkoutNote(state, sha.head);
  assert.ok(note.includes(sha.main.slice(0, 7)) && note.includes(sha.head.slice(0, 7)));
});

test('головы PR в полном клоне нет вовсе — расхождение', async () => {
  git(repo, 'checkout', '-q', '--detach', sha.main);
  assert.equal((await checkoutHasHead('a'.repeat(40), { cwd: repo })).ok, false);
});

test('сбой git при проверке истории — судить не по чему', async () => {
  const exec = async (cmd, args) => {
    if (args.includes('merge-base')) throw Object.assign(new Error('fatal'), { code: 128 });
    return { stdout: git(repo, ...args.slice(2)) };
  };
  assert.deepEqual(await checkoutHasHead(sha.head, { cwd: repo, exec }), { ok: null, head: sha.main });
});

test('мелкий клон: merge-коммит узнаётся по родителям, иначе судить не по чему', async () => {
  git(repo, 'branch', '-f', 'merged', sha.merge);
  git(tmp, 'clone', '-q', '--depth', '1', '--branch', 'merged', `file://${repo}`, 'shallow');
  const cwd = join(tmp, 'shallow');
  assert.equal((await checkoutHasHead(sha.head, { cwd })).ok, true);
  const unknown = await checkoutHasHead('a'.repeat(40), { cwd });
  assert.equal(unknown.ok, null);
  assert.equal(checkoutNote(unknown, 'a'.repeat(40)), '');
});

test('не репозиторий и пустая голова — судить не по чему', async () => {
  assert.equal((await checkoutHasHead(sha.head, { cwd: tmp })).ok, null);
  assert.equal((await checkoutHasHead('', { cwd: repo })).ok, null);
});

const template = readFileSync(join(ROOT, 'examples/ci/pr-review.yml'), 'utf8');

test('шаблон потребителя: на код PR переключает второй шаг, первый чекаут ref не задаёт', () => {
  // Чекаут PR по ref положил бы код форка на диск раньше проверки: шаги с always() его бы запустили.
  const steps = [...template.matchAll(/^ {6}- (?:name|uses): (.*)$/gm)].map((m) => m[1]);
  assert.match(steps[0], /^actions\/checkout@/);
  assert.equal(steps[1], 'Switch to PR code on manual run');
  const first = template.indexOf('- uses: actions/checkout@');
  assert.doesNotMatch(template.slice(first, template.indexOf('\n\n', first)), /^\s*ref:/m);
});

test('шаблон потребителя: ручной запуск читает код PR, код форка в рабочий каталог не попадает', () => {
  const step = template.slice(template.indexOf('- name: Switch to PR code on manual run'));
  const script = step.slice(step.indexOf('run: |\n') + 7, step.indexOf('\n\n')).replace(/^ {10}/gm, '');
  git(repo, 'update-ref', 'refs/pull/1/head', sha.head);
  git(repo, 'checkout', '-q', '--detach', sha.main);
  git(repo, 'commit', '-q', '--allow-empty', '-m', 'fork');
  git(repo, 'update-ref', 'refs/pull/2/head', 'HEAD');
  git(repo, 'update-ref', 'refs/pull/3/head', sha.head);
  git(repo, 'update-ref', 'refs/pull/5/head', sha.head);
  git(repo, 'checkout', '-q', '-b', 'venv', sha.main);
  mkdirSync(join(repo, '.graphify/venv'), { recursive: true });
  writeFileSync(join(repo, '.graphify/venv/planted'), 'x');
  git(repo, 'add', '-f', '.');
  git(repo, 'commit', '-q', '-m', 'venv');
  git(repo, 'update-ref', 'refs/pull/4/head', 'HEAD');
  git(repo, 'checkout', '-q', 'main');
  git(tmp, 'clone', '-q', `file://${repo}`, 'ci');
  const cwd = join(tmp, 'ci');
  // API вместо сети: PR 3 открыл бот, на PR 5 API не отвечает.
  mkdirSync(join(tmp, 'bin'));
  writeFileSync(join(tmp, 'bin/curl'), `#!/usr/bin/env bash
case "\${!#}" in
  https://api.test/repos/o/r/pulls/3) echo '{"user":{"type":"Bot"},"head":{"user":{"type":"User"}}}' ;;
  https://api.test/repos/o/r/pulls/5) exit 22 ;;
  https://api.test/repos/o/r/pulls/*) echo '{"user":{"type":"User"}}' ;;
  *) exit 3 ;;
esac
`, { mode: 0o755 });
  const env = {
    ...ENV, PATH: `${join(tmp, 'bin')}:${ENV.PATH}`,
    GITHUB_API_URL: 'https://api.test', GITHUB_REPOSITORY: 'o/r', GH_TOKEN: 't',
  };
  const run = (pr) => {
    git(cwd, 'checkout', '-qf', 'main');
    const { status, stdout } = spawnSync('bash', ['-e', '-c', script], { cwd, env: { ...env, PR_NUMBER: pr }, encoding: 'utf8' });
    return { status, stdout, head: git(cwd, 'rev-parse', 'HEAD') };
  };
  const good = run('1');
  assert.deepEqual([good.status, good.head], [0, sha.head]);
  assert.equal(run('4').status, 0);
  assert.equal(existsSync(join(cwd, '.graphify')), false, 'venv из PR не должен сойти за готовый');
  for (const bad of ['2', '3', '5', '1/merge']) {
    const { status, stdout, head } = run(bad);
    assert.equal(status, 1, bad);
    assert.match(stdout, /::error::/);
    assert.equal(head, sha.main, 'отклонённый код не остаётся в рабочем каталоге');
  }
});

test('шаблон потребителя: ручной запуск не пишет кэш — он попал бы в область main', () => {
  assert.doesNotMatch(template, /uses: actions\/cache@/, 'слитный cache сохраняет в конце джоба, после кода PR');
  const saves = template.split('\n      - ').filter((s) => s.includes('actions/cache/save@'));
  assert.equal(saves.length, 1);
  assert.match(saves[0], /if: .*github\.event_name != 'workflow_dispatch'/);
  assert.match(template, /cache: \$\{\{ github\.event_name != 'workflow_dispatch' && 'npm' \|\| '' \}\}/);
});
