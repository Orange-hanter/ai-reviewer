// Пути изменённых файлов приходят из диффа PR и уходят в argv eslint/ast-grep.
// Файл `app/--config=evil.ts` не должен стать опцией линтера, а текст из кода PR — сорвать разбор
// вывода линтера.

import './helpers/reference-profile.mjs';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { chmod, mkdir, mkdtemp, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { runEslintPrescan } from '../lib/prescan.mjs';
import { runAstgrepPrescan } from '../lib/astgrep.mjs';
import { toolPathArg } from '../lib/prescan-shared.mjs';
import { defaultRustBin } from '../lib/rust-bin.mjs';

const EVIL = 'app/--config=evil.ts';

async function script(path, body) {
  await mkdir(join(path, '..'), { recursive: true });
  await writeFile(path, `#!/bin/sh\n${body}`);
  await chmod(path, 0o755);
}

async function inTmp(fn) {
  const prev = process.cwd();
  const dir = await mkdtemp(join(tmpdir(), 'prescan-argv-'));
  process.chdir(dir);
  try {
    return await fn(dir);
  } finally {
    process.chdir(prev);
  }
}

test('toolPathArg: путь с ведущим дефисом не читается как опция', () => {
  assert.equal(toolPathArg('--config=evil.ts'), './--config=evil.ts');
  assert.equal(toolPathArg('-r.ts'), './-r.ts');
  assert.equal(toolPathArg('server/a.ts'), 'server/a.ts');
  assert.equal(toolPathArg('a-b.ts'), 'a-b.ts');
});

test('runEslintPrescan: путь из диффа с ведущим дефисом уходит позиционным аргументом', async () => {
  await inTmp(async (dir) => {
    await mkdir(join(dir, 'app/node_modules/eslint'), { recursive: true });
    await writeFile(join(dir, 'app/node_modules/eslint/package.json'), '{}');
    await script(
      join(dir, 'app/node_modules/.bin/eslint'),
      '[ "$4" = ./--config=evil.ts ] || { echo "bad args: $*" >&2; exit 9; }\necho "[]"\n',
    );
    const r = await runEslintPrescan([EVIL], { prescan: { enabled: true, appDir: 'app', maxFiles: 30 } });
    assert.equal(r.error, undefined, JSON.stringify(r));
    assert.equal(r.scanned, 1);
  });
});

test('runAstgrepPrescan: путь из диффа с ведущим дефисом уходит позиционным аргументом', async () => {
  await inTmp(async (dir) => {
    await mkdir(join(dir, 'app'), { recursive: true });
    await writeFile(join(dir, 'sgconfig.yml'), 'ruleDirs: []\n');
    await script(
      join(dir, 'bin/ast-grep'),
      '[ "$5" = ./--config=evil.ts ] || { echo "bad args: $*" >&2; exit 9; }\necho "{}"\n',
    );
    const r = await runAstgrepPrescan([EVIL], {
      prescan: {
        enabled: true, appDir: 'app', maxFiles: 30,
        astgrep: { enabled: true, configPath: join(dir, 'sgconfig.yml'), bin: './bin/ast-grep' },
      },
    });
    assert.equal(r.error, undefined, JSON.stringify(r));
    assert.equal(r.scanned, 1);
  });
});

/** Каталог с фиктивным eslint, который печатает `stdout`. */
async function withEslint(stdout, fn) {
  await inTmp(async (dir) => {
    await mkdir(join(dir, 'app/node_modules/eslint'), { recursive: true });
    await writeFile(join(dir, 'app/node_modules/eslint/package.json'), '{}');
    await writeFile(join(dir, 'app/out.json'), stdout);
    await script(join(dir, 'app/node_modules/.bin/eslint'), 'cat out.json\nexit 1\n');
    await fn({ prescan: { enabled: true, appDir: 'app', maxFiles: 30 } });
  });
}

test('runEslintPrescan: непарный суррогат в сообщении не прячет блокирующую находку', async () => {
  // import '\ud83d' в коде PR: eslint цитирует строку, JSON пишет её как \ud83d.
  const stdout = '[{"filePath":"app/server/a.ts","messages":[{"ruleId":"no-restricted-imports","severity":2,'
    + '"line":3,"message":"\'\\ud83d\' import is restricted"}]}]';
  await withEslint(stdout, async (cfg) => {
    const r = await runEslintPrescan(['app/server/a.ts'], cfg);
    assert.equal(r.error, undefined);
    assert.deepEqual(r.findings.map((f) => [f.file, f.line, f.prescanBlock]), [['app/server/a.ts', 3, true]]);
  });
});

test('runEslintPrescan: упавший мост — error в результате, а не исключение мимо гейта', async () => {
  await withEslint('[]', async (cfg) => {
    const bin = join(process.cwd(), 'broken');
    await script(bin, 'exit 3\n');
    const { AI_REVIEWER_PRESCAN_BIN: prevBin, AI_REVIEWER_PRESCAN_FORCE_JS: forced } = process.env;
    process.env.AI_REVIEWER_PRESCAN_BIN = bin;
    delete process.env.AI_REVIEWER_PRESCAN_FORCE_JS;
    try {
      const logs = [];
      const r = await runEslintPrescan(['app/server/a.ts'], cfg, (s) => logs.push(s));
      assert.deepEqual(r.findings, []);
      assert.ok(r.error);
      assert.match(logs.join('\n'), /prescan eslint failed \(fail-open\)/);
    } finally {
      if (prevBin === undefined) delete process.env.AI_REVIEWER_PRESCAN_BIN;
      else process.env.AI_REVIEWER_PRESCAN_BIN = prevBin;
      if (forced !== undefined) process.env.AI_REVIEWER_PRESCAN_FORCE_JS = forced;
    }
  });
});

test('runAstgrepPrescan: файл вне layerDirs сохраняет путь из диффа', async (t) => {
  if (process.env.AI_REVIEWER_ASTGREP_FORCE_JS === '1' || !existsSync(defaultRustBin('astgrep'))) {
    t.skip('правка только в Rust');
    return;
  }
  await inTmp(async (dir) => {
    await mkdir(join(dir, 'app'), { recursive: true });
    await writeFile(join(dir, 'sgconfig.yml'), 'ruleDirs: []\n');
    // ast-grep печатает путь так, как получил: относительно своего cwd (app/).
    await script(join(dir, 'bin/ast-grep'), 'echo "{\\"ruleId\\":\\"no-debugger\\",\\"file\\":\\"$5\\"}"\n');
    const cfg = {
      prescan: {
        enabled: true, appDir: 'app', maxFiles: 30,
        astgrep: { enabled: true, configPath: join(dir, 'sgconfig.yml'), bin: './bin/ast-grep' },
      },
    };
    for (const file of ['app/drizzle.config.ts', 'app/server/a.ts']) {
      const r = await runAstgrepPrescan([file], cfg);
      assert.deepEqual(r.findings.map((f) => f.file), [file], JSON.stringify(r));
    }
  });
});
