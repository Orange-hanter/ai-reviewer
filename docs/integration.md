---
type: guide
status: active
owner: ai-reviewer
source_of_truth: true
last_updated: 2026-11-01
---

# Интеграция в репозиторий-потребитель

Движок живёт в отдельном репозитории и **никогда не берётся из кода PR**: CI выкачивает его
по пину — так вредоносный PR не сможет выполнить свой код с секретами прогона.

Готовые шаблоны workflow — в [`examples/ci/`](../examples/ci/).

## 1. Пин версии

```
ops/ai-reviewer-ref     # одна строка: тег (v0.10.0); SHA допустим, но тогда без Rust-бинарей — на JS-копиях
```

Обновление версии движка = правка одной строки в PR: видно в диффе, откатывается ревертом.

## 2. Профиль проекта

```
ops/ai-review/profile.json      # см. docs/profiles.md
ops/ai-review/repo-rules.md     # правила проекта для промпта
```

Данные обучения тоже живут у потребителя (движок их не хранит):

```
ops/ai-review/feedback/fp-feedback.jsonl     # журнал 👍/👎
ops/ai-review/feedback/fp-patterns.jsonl     # промоутнутые паттерны FP
ops/ai-review/fixtures/                      # fixtures, выросшие из своих FP
```

## 3. Workflow

```yaml
      - uses: actions/checkout@v7
        with:
          fetch-depth: 0

      # Ручной запуск получает main, а дифф — из PR: шаг «Switch to PR code on manual run» проверяет, что
      # PR не из форка, и переключает каталог на его код. Тело шага — в examples/ci/pr-review.yml.

      - name: Read pinned engine ref
        id: pin
        env:
          BASE_REF: ${{ github.base_ref }}
        run: |
          BASE_REF="${BASE_REF:-main}"
          [[ "$BASE_REF" =~ ^[A-Za-z0-9_./-]+$ ]] || { echo "invalid BASE_REF"; exit 1; }
          # Пин читаем из БАЗОВОЙ ветки: файл из кода PR позволил бы подменить движок.
          REF="$(git show "origin/$BASE_REF:ops/ai-reviewer-ref" | tr -d '[:space:]')"
          [[ "$REF" =~ ^[A-Za-z0-9_./-]+$ ]] || { echo "invalid engine ref"; exit 1; }
          echo "ref=$REF" >> "$GITHUB_OUTPUT"

      - name: Checkout pinned AI review engine
        uses: actions/checkout@v7
        with:
          repository: Orange-hanter/ai-reviewer
          ref: ${{ steps.pin.outputs.ref }}
          path: .ai-reviewer-engine

      # Готовые Rust-бинари движка из релиза того же тега: sha256 + build provenance,
      # без gh на раннере — пиненный gh. Тело шага — в examples/ci/pr-review.yml.
      - name: Download engine binaries
        env:
          REF: ${{ steps.pin.outputs.ref }}
          GH_TOKEN: ${{ github.token }}
        run: |
          # … скопируйте тело шага из examples/ci/pr-review.yml

      - name: Run AI review
        env:
          GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          PR_NUMBER: ${{ github.event.pull_request.number }}
          OLLAMA_API_KEY: ${{ secrets.OLLAMA_API_KEY }}
          REVIEW_PROFILE: ops/ai-review/profile.json
        run: node .ai-reviewer-engine/bin/pr-review.mjs
```

Полный шаблон со всеми моделями, бюджетами и артефактами —
[`examples/ci/pr-review.yml`](../examples/ci/pr-review.yml).

Требования к правам job'а: `contents: read`, `pull-requests: write`. **Не** давайте
`contents: write` job'у, который исполняет линтеры на коде PR (flat-config eslint — это
исполняемый JS из чекаута PR).

## 4. Остальные workflow

| Шаблон | Что делает |
|--------|------------|
| [`pr-review.yml`](../examples/ci/pr-review.yml) | Ревью PR (гейт) |
| [`pr-review-feedback.yml`](../examples/ci/pr-review-feedback.yml) | Сбор 👍/👎 и метки → bot PR с журналом |
| [`pr-review-feedback-promote.yml`](../examples/ci/pr-review-feedback-promote.yml) | Еженедельно: ≥2 одинаковых FP → паттерн + fixture |
| [`pr-review-metrics.yml`](../examples/ci/pr-review-metrics.yml) | Сводка по observability-логам прогонов |

Оба диспатчимых workflow потребителя (`ci.yml`, `pr-review.yml`) должны иметь
`workflow_dispatch:` — feedback-бот дёргает их после мержа данных.

### Ревью PR самого движка

Репозиторий движка ревьюит свои PR тем же гейтом — [`.github/workflows/pr-review.yml`](../.github/workflows/pr-review.yml).
Пина здесь нет: движок и код PR — один репозиторий, поэтому движок чекаутится по `base.sha`
PR в `engine/` и собирается `cargo build --locked` из его `Cargo.lock`; профиль
`.ai-reviewer.json` и его вход движок читает из той же base-ревизии
(`REVIEW_PROFILE_TRUSTED=1` + `REVIEW_BASE_REF`). Код PR чекаутится рядом, в `pr/`, а venv graphify —
в `$RUNNER_TEMP`: ни один исполняемый путь не лежит внутри чекаута PR, иначе закоммиченный
через `git add -f` файл по этому пути исполнился бы с секретами. Код PR с ключом LLM не
исполняется, и PR не ослабляет правила собственного ревью: правка движка включается со
следующего PR после мержа.
prescan выключен (нет eslint, ast-grep ruleset под TypeScript), blast-radius — по графу
graphify. Провайдер — OpenRouter (секрет `OPENROUTER_API_KEY`), ростер — как у потребителя
Orakul ([examples/consumers/orakul](../examples/consumers/orakul/README.md)), кроме verifier'а:
`xiaomi/mimo-v2.6-pro` с запасным `openai/gpt-6-luna`. С 2026-11-02, после таймаутов агрегатора
на Ollama Cloud. Судья гейта здесь в тени (`REVIEW_JUDGE: shadow`): копим прогоны для выбора
дефолта (RFC 13). Без секрета job пропускает ревью с
предупреждением. PR из форков
и черновики не ревьюятся.

## 5. Что нужно от репозитория

| Компонент | Для чего | Если нет |
|-----------|----------|----------|
| `OLLAMA_API_KEY` (или `LLM_API_KEY` + `LLM_BASE_URL`, например OpenRouter) | LLM-слой | ревью не запускается: soft-fail, exit `0` при любом `REVIEW_LLM_REQUIRED` |
| `gh` CLI на раннере | проверка provenance Rust-бинарей | шаблон ставит пиненный gh 2.102.0 (linux); на macOS-раннере без gh — JS-копии |
| `node_modules` c eslint в `layout.appDir` | eslint prescan | prescan пропускается |
| `@ast-grep/cli` | ast-grep prescan | пропускается |
| Граф graphify | blast-radius | пустой blast-radius |
| Метка `ai-review-fp` | ручная разметка FP | harvest берёт только реакции |

Всё перечисленное fail-open: ревью деградирует или пропускается, merge не блокируется.
`REVIEW_LLM_REQUIRED=1` действует, только когда ключ задан, но все модели прогона упали:
тогда гейт fail-closed. Отсутствие ключа — конфигурация, а не аутедж, и блоком не считается.

### Судья гейта (по умолчанию выключен)

Без `REVIEW_JUDGE` вердикт считается как раньше. Судья ([RFC 13](../proposals/13-gate-judge.md),
[переменные](configuration.md#судья-гейта)) — ещё один вызов модели на прогон; нужен Rust-бинарь
`gate_judge` из релиза.

1. `REVIEW_JUDGE: shadow` — merge решает прежний гейт, в sticky появляется строка с решением судьи и
   пометкой «тень». С этого и начинайте: `npx pr-review-metrics` покажет, как часто судья расходится с
   гейтом.
2. `REVIEW_JUDGE: '1'` — решение исполняется, и exit code больше не равен «есть critical/major → 1»:
   неподтверждённый блокер может быть снят, а доказуемый minor — заблокировать merge. Блокер,
   подтверждённый verifier'ом или блокирующим правилом prescan, не снимается.

Откат — `REVIEW_JUDGE: '0'`.

## 6. Локальный прогон

```bash
git diff origin/main... > /tmp/changes.patch
OLLAMA_API_KEY=… REVIEW_PROFILE=ops/ai-review/profile.json \
  node .ai-reviewer-engine/bin/pr-review.mjs --dry-run --diff /tmp/changes.patch
```

В монорепо удобно держать клон движка рядом и запускать `node ../ai-reviewer/bin/pr-review.mjs`.

## 7. Swarm / оркестратор (E22–E23)

При `REVIEW_EXPORT=1` в каталоге экспорта появляются:

- `<tool>.json` — полный payload, включая поле `swarm`;
- `<tool>-swarm.json` — только контракт внешнего вердикта.

Описание полей и правила `strong` — [swarm.md](swarm.md). Готовый kit для Orakul:
[`examples/consumers/orakul/`](../examples/consumers/orakul/).

## 8. Обновление версии

1. В движке: зелёный `npm run check` (`npm test` + `npm run eval` + `check:rust`: `cargo build`,
   `cargo test`, паритет JS ↔ Rust), тег `vX.Y.Z`. После публикации GitHub-релиза workflow
   `release-binaries` прикладывает к нему архивы Rust-бинарей и sha256. Дождись их: шаблон
   потребителя качает бинари по пину, а без архива движок работает на deprecated JS-копиях.
   Пин на SHA или ветку архива не находит — пиньте тег.
2. У потребителя: правка `ops/ai-reviewer-ref` → PR → ревью нового движка идёт **старым**
   (пин читается из базовой ветки) → merge.
3. Первый прогон после bump сравнить с предыдущим: Δ-блок в sticky показывает, что изменилось
   в наборе находок на том же коде.
