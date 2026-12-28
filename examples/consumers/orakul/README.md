# Миграция Orakul на пин ai-reviewer

1. Скопировать в Orakul:
   - `profile.json` + `repo-rules.md` → `ops/ai-review/`
   - `ai-reviewer-ref` → `ops/ai-reviewer-ref` (одна строка `v0.10.0`)
2. В `.github/workflows/pr-review.yml` заменить шаг `Run AI review` (git archive
   `ops/pr-review`) на шаги из `examples/ci/pr-review.yml`: Read pin → Checkout
   `Orange-hanter/ai-reviewer` → Download engine binaries → `node
   .ai-reviewer-engine/bin/pr-review.mjs` с `REVIEW_PROFILE=ops/ai-review/profile.json`.
   Шаг бинарей (с 0.6) качает нативное ядро из релиза по тегу пина. Без него движок
   работает на deprecated JS-копиях, без нового каскада и промптов.
3. Feedback / fixtures / ast-grep остаются в `ops/pr-review/` (пути в профиле).
4. Исполняемый вендорный entry (`ops/pr-review.mjs` в гейте) больше не используется.
5. После пина: оркестратор / swarm читает артефакт `*-swarm.json`
   (см. [docs/swarm.md](../../../docs/swarm.md)).
6. Провайдер Orakul — OpenRouter (с 2026-10-15). Рекомендуемый ростер для шага `Run AI review`
   (secret `OPENROUTER_API_KEY`), замер 2026-12-24 — [model-tuning.md](../../../docs/model-tuning.md):

   ```yaml
   LLM_API_KEY: ${{ secrets.OPENROUTER_API_KEY }}
   LLM_BASE_URL: https://openrouter.ai/api/v1
   MOA_SPECIALIST_MODELS: security:meta/muse-ember-1.1,correctness:deepseek/deepseek-v4.1-flash-1214,architecture:deepseek/deepseek-v4.1-flash-1214
   MOA_AGGREGATOR: anthropic/claude-haiku-5.5
   OLLAMA_MODELS_FALLBACK: z-ai/glm-5.3-flash
   REVIEW_VERIFIER_MODEL: mistralai/mistral-5-flash
   REVIEW_VERIFIER_FALLBACK_MODEL: openai/gpt-6-luna
   LLM_MODEL_SETTINGS: '{"deepseek/deepseek-v4.1-flash-1214":{"effort":"none"},"meta/muse-ember-1.1":{"effort":"low","maxTokens":16000},"mistralai/mistral-5-flash":{"effort":"low"},"z-ai/glm-5.3-flash":{"effort":"high","maxTokens":12000}}'
   ```

   deepseek без рассуждения; у muse, mistral и glm оно обязательное (`none` → 400).
   Прежний verifier `minimax/minimax-m3.1-flash:free` снят провайдером 2026-10-22 (404): с ним
   каждый батч уходит на запасную модель.
   Ветки правок в Orakul — `fix/…` или `feat/…`: CI Orakul (`ci.yml`) других префиксов не ловит.
