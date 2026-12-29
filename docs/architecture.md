---
type: architecture
status: active
owner: ai-reviewer
source_of_truth: true
last_updated: 2026-11-01
last_reviewed: 2026-09-29
---

# Архитектура

Автоматическое ревью pull request'а: unified diff → blast-radius по графу кода →
детерминированный prescan → LLM (Mixture-of-Agents) → inline + sticky в GitHub.

Merge блокируется exit-кодом `1` только на **подтверждённых** блокерах (`critical`/`major`).
При `REVIEW_JUDGE=1` (по умолчанию выключен) последнее слово у судьи гейта: он может снять
неподтверждённый блокер и поднять до блока доказуемую находку любой severity.
Инфра-сбои (модель, GitHub, граф) — мягкий exit `0`; исключение — полный аутедж LLM при
`REVIEW_LLM_REQUIRED=1`: без ревью гейт не может подтвердить PR.

## Поток данных

```mermaid
flowchart TB
  subgraph inputs [Вход]
    GH[GitHub PR diff]
    GF[Graphify affected]
    PRIOR[Prior findings из sticky]
    PROF[Профиль проекта]
  end

  subgraph pipeline [pipeline.mjs]
    ROUTE[router: skip / light / full]
    PARSE[parseDiff + чанки]
    CTX[окна ±40 строк вокруг изменений + blast-radius]
    PRE[prescan: eslint + ast-grep]
    ENG[engine: advisors → aggregator]
    VER[verifier Pass B]
    FILT[FP-фильтр + кластеризация + гейт]
    JDG[судья гейта, если включён]
    ACT[actionability: inline или свод]
    OUT[inline + sticky + Δ-блок]
  end

  GH --> ROUTE --> PARSE --> CTX --> ENG
  GF --> CTX
  PROF --> PRE
  PRE --> ENG
  PRIOR --> ENG
  ENG --> VER --> FILT --> JDG --> ACT --> OUT --> GH
  OUT --> EXP[JSON + SARIF artifact]
  OUT --> OBS[JSONL run log]
```

## Модули

| Модуль | Назначение |
|--------|------------|
| `bin/pr-review.mjs` | CLI полного прогона |
| `pipeline.mjs` | `createReviewPipeline()`, `run()` / `runDetailed()`, `runReview()` — оркестрация |
| `lib/profile.mjs` | [Профиль проекта](profiles.md): маркеры, правила, раскладка, пути |
| `lib/config.mjs` | `loadReviewConfig()` — профиль + env + CLI в один замороженный объект |
| `lib/router.mjs` | Классификация путей диффа и маршрут skip / light / full |
| `lib/diff.mjs` | Парсинг diff, чанкинг, аннотация номеров строк |
| `lib/context-window.mjs` | Окна контекста ±`REVIEW_CONTEXT_MARGIN` вокруг изменённых строк (advisors, жюри) и строк-кандидатов (verifier); короткий файл — целиком ([RFC 07](../proposals/07-windowed-file-context.md)) |
| `lib/checkout.mjs` | Содержит ли рабочее дерево голову PR; если нет — предупреждение в логе и отчёте |
| `lib/incremental.mjs` | Инкрементальный прогон: перенос находок файлов с неизменным входом модели (`REVIEW_INCREMENTAL`, [RFC 05](../proposals/05-incremental-review.md)) |
| `lib/graphify.mjs` | `graphify affected` → blast-radius изменённых символов |
| `rust/src/contract.rs` | Изменён ли символ в PR: `unchanged` / `added` / `body` / `signature` / `unknown` — отсев до blast-radius |
| `lib/blast-findings.mjs` | Детерминированные major по cross-layer/community callers (soft: блок merge только после verifier) |
| `lib/prescan.mjs`, `lib/astgrep.mjs`, `lib/prescan-shared.mjs` | eslint + ast-grep по изменённым файлам |
| `lib/engine.mjs` | MoA и consensus, fallback моделей, дедлайн прогона |
| `lib/chunk-routing.mjs` | Чанк без исполняемого файла → один агрегатор без жюри ([RFC 04](../proposals/04-token-economy.md)) |
| `lib/specialist-merge.mjs` | Роли на одной модели — одним вызовом и разбор ответа обратно по ролям (RFC 04) |
| `lib/llm.mjs` | Клиент LLM: семафоры и AIMD по 429, учёт цены, отказ по исчерпанной квоте, `LLM_MODEL_SETTINGS`; HTTP, SSE и каскад ретраев — в бинаре `rust/src/llm.rs`, `rust/src/llm/cascade.rs` (`lib/ollama.mjs` — deprecated re-export) |
| `lib/cost.mjs` | Учёт токенов и оценка стоимости прогона (`REVIEW_PRICE_JSON`) |
| `lib/prompt.mjs` | Обёртка над `rust/src/prompt.rs`: системные промпты aggregator, advisors, verifier — на английском, вывод модели тоже на английском (RFC 22); JS-копия текстов deprecated (RFC 20) |
| `lib/prompt-layout.mjs` | Раскладка сообщений под префиксный кэш: общая рамка и контекст чанка до инструкции роли (RFC 04) |
| `lib/specialists.mjs` | Роли advisors + refutation жюри |
| `lib/verifier.mjs` | Pass B: доказать / отклонить / понизить кандидатов в блокеры |
| `lib/findings.mjs` | Нормализация, FP-фильтр, кластеризация, гейт |
| `lib/actionability.mjs` | Маршрут находки по доказуемости, а не по ярлыку severity |
| `lib/report.mjs` | Sticky, Δ-блок, машинный футер, свод advisory |
| `lib/history.mjs` | Номер прогона и возраст находки между прогонами; расчёт — `rust/src/history.rs`, JS-копии нет (RFC 13) |
| `lib/gate-judge.mjs` | Судья гейта: досье без кода, вызов модели и применение её вердикта в коридоре; расчёт и промпт — `rust/src/gate_judge.rs`, JS-копии нет. Стадия — `runJudgeStage` в `pipeline.mjs`, между гейтом и маршрутом, по умолчанию выключена ([RFC 13](../proposals/13-gate-judge.md)) |
| `lib/triage.mjs` | Авто-ответ и resolve на своих тредах с известным FP |
| `lib/github.mjs` | GitHub API: sticky, inline-треды, реакции |
| `lib/feedback.mjs`, `feedback/*` | Сбор 👍/👎 → JSONL → паттерны и fixtures |
| `lib/export.mjs` | JSON + SARIF артефакт прогона (+ sidecar swarm) |
| `lib/swarm.mjs` | E22/E23: `strong` verdict + `suggestedScopeFiles` для оркестратора |
| `lib/structure*.mjs` | Off-PR structure facts/assessment: Graphify + SCIP + LCOV + scenario evidence |
| `bin/pr-review-structure.mjs` | CLI structure facts, assessments, drift и cod-doc Markdown projection |
| `bin/pr-review-structure-mcp.mjs` | Pinned-SHA `structure_context` для агентов |
| `bin/pr-review-mcp.mjs` | Агентный dry-run ревью (`review_run` / дешёвые стадии); не гейт |
| `lib/mcp-stdio.mjs` | Общий Content-Length транспорт обоих MCP |
| `lib/review-mcp.mjs` | Тулзы ревью-MCP: пин, confinement, slim preview, sidecar |
| `cursor-plugin/` | Cursor Plugin: команды, skill, rule; оба MCP. Не гейт |
| `lib/observability.mjs`, `lib/metrics.mjs` | JSONL-лог прогонов и сводка по нему |
| `lib/eval.mjs` | Golden fixtures без LLM |
| `rust/` | Rust-порт части `lib/*.mjs`, основная реализация с 0.6 (RFC 20): обёртка находит бинарь через `lib/rust-bin.mjs`, при отсутствии — deprecated JS-копия (см. ниже) |

**Rust-слой.** Модули `diff`, `router`, `findings`, `engine`, `llm`, `prompt`, `specialists`,
`verifier`, `report`, `github`, `export`, `actionability`, `metrics`, `config`/`profile`,
`json` и `structure-*` — тонкие JS-обёртки над бинарями (JSON на stdin). Путь к бинарю —
`lib/rust-bin.mjs`: `AI_REVIEWER_RUST_BIN_DIR` → `rust/target/debug` → `rust/target/release` →
`rust/bin` (архив релиза у потребителя). С 0.6 Rust — основная реализация, JS-копии deprecated
([RFC 20](../proposals/20-rust-primary.md)): бинаря нет — работает JS-копия без новых правок
(каскад ретраев, промпты 0.6+, `LLM_MODEL_SETTINGS` она не знает); `AI_REVIEWER_<MOD>_BIN` переопределяет путь,
`AI_REVIEWER_<MOD>_FORCE_JS=1` включает чистый JS. Расхождение сторон ловят скрипты
`rust/parity/*.parity.mjs` (`npm run check:parity`). Оркестрация (`pipeline.mjs`,
`chunk-routing`, `specialist-merge`, `incremental`) остаётся в JS.

**Walkthrough отчёта** — описания изменений от жюри, а не вердикт: `summary` жюри описывает
свою часть PR, `pickAggregateSummary` (`lib/engine.mjs`) склеивает до трёх разных описаний
кодовых чанков. Вердикт выносит только гейт (баннер блока): он видит все части и verifier.

## Ключевые решения

### Маршрут находки — по доказуемости

Раньше маршрут задавала severity, то есть ярлык модели: одна и та же тема на трёх прогонах
одного sha получала critical, major и minor. Теперь **блокировка** осталась по severity (её может изменить только судья гейта, см. ниже), а
**где показывать** считается по детерминированным сигналам, которые пайплайн уже имеет:
подтверждение prescan'ом на той же строке, вердикт verifier'а, повтор с прошлого прогона,
независимый консенсус моделей, чувствительная зона файла, наличие конкретного фикса.
Порог — `REVIEW_ACTIONABILITY_MIN`, веса — в [`lib/actionability.mjs`](../lib/actionability.mjs).
Скор один на прогон: `scoreFindings` пишет его в каждую находку после verifier'а, маршрут берёт готовый.

### Blast-radius по графу кода

Символы для Graphify берутся не только из hunk-строк: если в диффе правят тело функции
без строки `export`, [`collectBlastSymbols`](../lib/diff.mjs) добирает экспорты из полного
текста затронутых файлов. Отсутствующий `graph.json` — мягкий skip (`graph_missing`), без
вызова `affected`. После `affected` движок обогащает deps из того же `graph.json`: имя
caller, confidence ребра, community (маркер `cross-community`). LLM и verifier обязаны
опираться на перечисленных callers и не выдумывать зависимости вне секции Blast-radius.

### Сходимость между прогонами

Sticky несёт скрытый машинный футер `<ns>-data:` с находками, отпечатками кода и историей
прогонов. Следующий прогон читает его и: показывает Δ (что появилось/ушло), не переоткрывает
уже закрытые темы, не переформулирует их заново. Отпечаток — это код, на который показывает
находка: код изменился → находка снимается, код на месте → переносится.

Там же `runIndex` — номер прогона по PR (`runs` хранит только пять последних) — и у находки,
простоявшей больше одного прогона, `seen` и `firstSeenSha`. Возраст считает `lib/history.mjs` один
раз за прогон, сразу после отпечатков; `lib/report.mjs` его только записывает
([RFC 13](../proposals/13-gate-judge.md)).

Футер пишет только полный отчёт. Под заметкой о сбое и отчётом роутера `upsertSticky` сохраняет
данные прошлого полного прогона блоком `<ns>-prior-data:`. Ключ другой намеренно: `<ns>-data:`
потребители читают как вердикт показанного отчёта.

Стабильность набора меряется Jaccard по **точкам кода** (не по формулировкам): модели
перефразируют один дефект, а место в коде воспроизводимо. Воспроизводимость **вердикта**
(блокировал / нет) считается отдельно по прогонам одного sha.

Маркер комментария — часть профиля. **Смена namespace на живом репозитории рвёт эту цепочку**:
прошлые sticky/inline перестают быть «своими».

«Свой» комментарий — маркер **и** автор из `REVIEW_TRUSTED_AUTHORS`. Маркер может написать
любой, кто комментирует PR; без проверки автора поддельный футер попадал бы в промпт
агрегатора как «прошлые находки» и в Δ-блок, а upsert перезаписывал бы чужой комментарий.

### Два независимых судьи перед блоком

Aggregator собирает находки из advisors и обязан к каждой приложить refutation по ролям.
Verifier (отдельная модель, вне пула advisors) доказывает или отклоняет кандидатов в блокеры.
При `REVIEW_VERIFIER_STRICT=1` отсутствие вердикта понижает находку до minor — блок требует
подтверждения второй моделью.

### Судья гейта — третий, в коридоре

Гейт решает по каждой находке отдельно и не видит набора: пять подтверждённых minor в одном файле его
не остановят, а догадка с ярлыком major остановит. Судья ([RFC 13](../proposals/13-gate-judge.md)) — один вызов модели поверх готового
набора: находки, вердикты, скор, история прогонов; кода и диффа он не видит. Его ответ исполняет код
(`rust/src/gate_judge.rs`) в пределах двух правил:

1. **Снять нельзя подтверждённое.** Блокер с `verified` от verifier'а или от блокирующего правила prescan
   остаётся при любом ответе и на любом номере прогона.
2. **Поднять можно только доказуемое:** находку prescan, находку со скором не ниже
   `REVIEW_JUDGE_PROMOTE_MIN` или находку файла, где подтверждённых minor/nit не меньше
   `REVIEW_JUDGE_MINOR_QUORUM`.

Находок судья не создаёт, verifier не заменяет. При строгом verifier'е неподтверждённых блокеров
почти нет, поэтому там судья в основном ужесточает гейт. «Устали на пятом круге» он не лечит: номер
прогона и возраст находки ему видны, но пропустить подтверждённый дефект они не дают (решение В1).

Сбой судьи оставляет решение гейта прежним, при недоступном LLM он не вызывается. При
`REVIEW_JUDGE=1` решение пишется в `consensusBlock`, поэтому sticky, маршрут, артефакт и exit code
читают одно и то же. В `shadow` находки не меняются: решение видно только в строке sticky, блоке
`judge` артефакта и событии `judge` — по этим данным выбирается дефолт.

### Prescan раньше LLM

eslint и ast-grep дают детерминированные находки на изменённых файлах: они и блокируют
по своим правилам, и уходят в промпт как «уже сказано, не повторяй». Scope ast-grep правил
и исключения — из профиля: правило «client не импортирует server» осмысленно только там, где
такие слои есть.

## Режимы LLM

**MoA (по умолчанию).** Specialist advisors (security / correctness / architecture) пишут
prose-разбор → жюри-агрегатор синтезирует JSON-находки с refutation по каждой претензии →
verifier проверяет кандидатов в блокеры. Агрегатор и verifier не входят в пул advisors.

**Consensus.** `REVIEW_MODE=consensus`: каждая модель проходит каждый чанк, блокером
становится кластер, набравший `REVIEW_CONSENSUS` независимых подтверждений.

### Structure — отдельный доказательный контур

[`docs/structure.md`](structure.md) описывает анализ структуры, контрактов и тестовых
сценариев. Он не участвует в merge-гейте. Graphify даёт topology, SCIP уточняет semantic
symbols/ranges, LCOV фиксирует execution, mutation/property providers — качество сценариев.
Провайдеры отдают receipts; статусы `covered|partial|missing|unverifiable` считает только
детерминированный assessment engine. Контекст для планирования всегда привязан к SHA или
fingerprint snapshot.

### Cursor Plugin — не гейт

Каталог [`cursor-plugin/`](../cursor-plugin/) подключает оба stdio MCP в IDE (slash-команды,
skill, rule). Находки в чате advisory; `previewWouldBlock` не блокирует merge. Merge-гейт —
только CI `pr-review` (`exit 1`).

## Границы

| В scope | Вне scope |
|---------|-----------|
| Логика, безопасность, границы слоёв, blast-radius регрессии | Стиль и форматирование (это работа eslint/tsc) |
| Снижение FP: refutation, verifier, паттерны, actionability | Замена human review |
| Воспроизводимый гейт на fixtures | Готовый пресет под любой стек без профиля |

## Проверки самого движка

| Что | Команда |
|-----|---------|
| Юнит + контракты | `npm test` |
| Golden fixtures без LLM | `npm run eval` |
| Rust: `cargo build` + `cargo test` + паритет JS ↔ Rust | `npm run check:rust` (паритет отдельно — `npm run check:parity`) |
| Всё выше, как в CI | `npm run check` |
| Shadow-прогон с LLM на размеченных диффах | `OLLAMA_API_KEY=… npx pr-review-gold` |

Регрессионный набор гоняется под reference-профилем `profiles/orakul.json` — тем же, на
котором движок работал до выноса в отдельный пакет.
