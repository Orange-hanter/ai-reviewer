---
type: guide
status: active
owner: ai-reviewer
source_of_truth: true
created: 2026-09-10
last_updated: 2026-12-25
---

# Документация для агента и разработчика

Канон гейта — [architecture.md](../architecture.md). L0-навигатор — [MASTER.md](../../MASTER.md).
Этот каталог — лог разработки: что решили и что прогнали. SemVer-релизы остаются в
[CHANGELOG.md](../../CHANGELOG.md). RFC пишутся **до** кода в [proposals/](../../proposals/).

## Что куда писать

| Документ | Тип в cod-doc | Когда |
|----------|---------------|--------|
| [journal.md](journal.md) | `journal` | решение, живой прогон, тупик или handoff сессии |
| [log/YYYY-MM-DD-*.md](log/) | `execution-log` | закрытая сессия с приёмкой плана |
| [CHANGELOG.md](../../CHANGELOG.md) | `journal` | только то, что увидит потребитель в релизе |
| [proposals/*.md](../../proposals/) | `design` | до кода, если решение дороже отката |
| [audit/YYYY-MM-DD-*.md](audit/) | `audit` | независимый разбор реализованного решения: находки со статусами, методология, вектор |

Не дублировать RFC в журнале целиком: в журнале — исход, в RFC — контракт.

## Sync в cod-doc

Проект `ai-reviewer` живёт на удалённом сервере cod-doc. CLI `doc import` / `doc export` для него
отказывает, работа — через MCP; `author` — тот, кому принадлежит токен.

После правки канона, не позже тега релиза:

1. Сравнить секции. `doc_get(include_sections=true)` отдаёт `content_hash` — sha256 тела секции
   уровня `##` без заголовка и без пустых строк по краям. То же считается по файлу из `main`.
   На `doc_drift_all` не полагаться: он сравнивает БД с копией репозитория на сервере, а она отстаёт.
2. Перенести разницу: изменённая секция — `doc_patch_section`, новая — `doc_add_section`,
   переименованная — `doc_rename_section`. Преамбула (текст до первого `##`) — `doc_update`.
3. Выровнять порядок — `doc_move_section`. `doc_add_section` с `position` соседей не сдвигает,
   поэтому без этого шага новые секции журнала и CHANGELOG встают вперемешку.
4. Снова сравнить хэши и порядок.

Новый документ — `doc_create`, секции, затем `doc_set_node`: без узла его не видно в дереве.
Не регистрировать `profiles/*.md` и `examples/consumers/*/repo-rules.md`: это payload `repoRules`
в промпт, не документ. Вне cod-doc также README каталогов данных (`fixtures/`, `gold/`,
`gold-public/`, `examples/`), `.github/` и `.cursor/plans/`: они живут в репозитории, а
`docs/README.md` на них ссылается.
