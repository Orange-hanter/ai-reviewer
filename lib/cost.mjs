/**
 * Учёт токенов и оценка стоимости LLM-вызовов за прогон.
 *
 * Расчёт — Rust (rust/src/cost.rs); накопитель вызовов прогона живёт здесь. Функции `*Js` — копия
 * для запуска без бинаря (RFC 20), сверка — rust/parity/gate-modules.parity.mjs.
 */

import { rustModule } from './rust-bin.mjs';

const runRust = rustModule('cost');

function parsePriceMapJs(raw) {
  if (!raw || typeof raw !== 'string' || !raw.trim()) return null;
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === 'object' ? parsed : null;
  } catch {
    return null;
  }
}

/**
 * Поля usage для события `llm_call` (AIR-006). `cached_tokens` — только когда провайдер его
 * отдал; иначе `provider_omits: true`: без отметки 0% hit в отчёте не отличить от «нечего
 * считать». Нет usage (сбой, DI-мок без токенов) — полей нет вовсе.
 *
 * Считается в JS: вызывается сразу после ответа модели, и сбой бинаря в телеметрии не должен
 * стоить уже оплаченного ответа. В Rust — usage_event_fields.
 */
export function usageEventFields(usage) {
  if (!usage || typeof usage !== 'object') return {};
  const tokens = [usage.prompt_tokens, usage.completion_tokens, usage.total_tokens];
  if (!tokens.some((n) => typeof n === 'number' && Number.isFinite(n))) return {};
  const fields = {
    prompt_tokens: usage.prompt_tokens,
    completion_tokens: usage.completion_tokens,
    total_tokens: usage.total_tokens,
  };
  const cached = Number(usage.cached_tokens);
  if (usage.cached_tokens != null && Number.isFinite(cached) && cached >= 0) fields.cached_tokens = cached;
  else fields.provider_omits = true;
  return fields;
}

/** JSON map {"model": {"in": dollars/1M prompt, "out": dollars/1M completion}} из REVIEW_PRICE_JSON. */
export function loadPriceMap(env = process.env) {
  const raw = env.REVIEW_PRICE_JSON;
  if (!raw || typeof raw !== 'string') return null;
  const r = runRust('loadPriceMap', { raw });
  return r === null ? parsePriceMapJs(raw) : r.priceMap;
}

/** Оценка $ по usage и таблице цен; null если цены неизвестны. */
export function estimateCost(usage, model, priceMap) {
  if (!usage || !priceMap || !model) return null;
  const r = runRust('estimateCost', { usage, model, priceMap });
  return r === null ? estimateCostJs(usage, model, priceMap) : r.usd;
}

function estimateCostJs(usage, model, priceMap) {
  if (!usage || !priceMap || !model) return null;
  const rates = priceMap[model] || priceMap['*'] || priceMap.default;
  if (!rates || typeof rates !== 'object') return null;
  const inRate = Number(rates.in);
  const outRate = Number(rates.out);
  if (!Number.isFinite(inRate) && !Number.isFinite(outRate)) return null;
  const prompt = Number(usage.prompt_tokens) || 0;
  const completion = Number(usage.completion_tokens) || 0;
  const dollars = (Number.isFinite(inRate) ? (prompt / 1_000_000) * inRate : 0)
    + (Number.isFinite(outRate) ? (completion / 1_000_000) * outRate : 0);
  return Number.isFinite(dollars) ? dollars : null;
}

/** Аккумулятор usage за прогон (engine → pipeline → buildSummary). */
export function createCostTracker(priceMap = null) {
  const records = [];
  return {
    record(usage, model, callType) {
      if (!usage) return;
      const { prompt_tokens, completion_tokens, total_tokens } = usage;
      records.push({ usage: { prompt_tokens, completion_tokens, total_tokens }, model, callType });
    },
    snapshot() {
      return runRust('snapshot', { records, priceMap }) ?? costSnapshotJs(records, priceMap);
    },
  };
}

function costSnapshotJs(records, priceMap) {
  const totals = {
    prompt_tokens: 0,
    completion_tokens: 0,
    total_tokens: 0,
    calls: 0,
    cost_usd: 0,
    cost_known: false,
  };
  const byModel = new Map();
  for (const { usage, model, callType } of records) {
    totals.prompt_tokens += usage.prompt_tokens || 0;
    totals.completion_tokens += usage.completion_tokens || 0;
    totals.total_tokens += usage.total_tokens || 0;
    totals.calls++;
    const cost = estimateCostJs(usage, model, priceMap);
    if (cost != null) {
      totals.cost_usd += cost;
      totals.cost_known = true;
    }
    const key = `${callType || '?'}/${model || '?'}`;
    const m = byModel.get(key) || { calls: 0, prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 };
    m.calls++;
    m.prompt_tokens += usage.prompt_tokens || 0;
    m.completion_tokens += usage.completion_tokens || 0;
    m.total_tokens += usage.total_tokens || 0;
    byModel.set(key, m);
  }
  return { ...totals, byModel: Object.fromEntries(byModel) };
}

/**
 * Эффективность прогона: токены на единицу результата. Смысл величин — «сколько стоило
 * одно замечание, доехавшее до человека», поэтому знаменатель это не число находок вообще
 * (их легко нагенерировать), а то, что реально заняло внимание: строка в PR и блокер.
 * Знаменатель 0 → поле отсутствует, а не Infinity: «ничего не нашли» — не бесконечная цена,
 * это отдельный случай, и тренд по нему считать нельзя.
 */
export function efficiencyMetrics(snapshot, outcome = {}) {
  const r = runRust('efficiencyMetrics', { snapshot: snapshot ?? null, outcome });
  return r === null ? efficiencyMetricsJs(snapshot, outcome) : r.metrics;
}

function efficiencyMetricsJs(snapshot, outcome) {
  const total = Number(snapshot?.total_tokens) || 0;
  if (!total) return null;
  const per = (n) => {
    const d = Number(n) || 0;
    return d > 0 ? Math.round(total / d) : undefined;
  };
  const out = {
    tokens_total: total,
    prompt_tokens: Number(snapshot?.prompt_tokens) || 0,
    completion_tokens: Number(snapshot?.completion_tokens) || 0,
    llm_calls: Number(snapshot?.calls) || 0,
    tokens_per_finding: per(outcome.total),
    tokens_per_inline: per(outcome.inline),
    tokens_per_blocker: per(outcome.blockers),
  };
  if (snapshot?.cost_known) out.cost_usd = Number(snapshot.cost_usd) || 0;
  for (const k of Object.keys(out)) if (out[k] === undefined) delete out[k];
  return out;
}

/** Короткая строка для sticky: `💰 ~$0.12 · 45k tokens`. */
export function formatCostStickyLine(snapshot) {
  if (!snapshot || !snapshot.total_tokens) return '';
  const tokens = snapshot.total_tokens;
  const tokStr = tokens >= 1_000_000
    ? `${(tokens / 1_000_000).toFixed(1)}M`
    : tokens >= 1000
      ? `${Math.round(tokens / 1000)}k`
      : String(tokens);
  if (snapshot.cost_known && snapshot.cost_usd > 0) {
    const usd = snapshot.cost_usd < 0.01
      ? snapshot.cost_usd.toFixed(3)
      : snapshot.cost_usd < 1
        ? snapshot.cost_usd.toFixed(2)
        : snapshot.cost_usd.toFixed(2);
    return `💰 ~$${usd} · ${tokStr} tokens`;
  }
  if (tokens > 0) return `💰 ${tokStr} tokens`;
  return '';
}
