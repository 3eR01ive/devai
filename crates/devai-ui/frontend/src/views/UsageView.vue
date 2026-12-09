<script setup lang="ts">
// Экран расхода токенов (task 01a1b851, REQ-USG-08). ОДИН снимок
// (`usage.overview`) отдаёт сутки, месяц, топ-задачи, прогноз «на сколько
// хватит» и строку суточного гейта. Окно ничего не складывает и не
// пересчитывает: все суммы и число прогонов приходят из операции чтения
// (REQ-USG-03 AC4). «Неизвестно» показывается числом прогонов, а не нулём.
import { onMounted, ref, watch } from "vue";
import { api, toUiError } from "../api";
import type { UiError, UsageBucketView, UsageOverviewView } from "../types";
import { money, tok } from "../usage-format";

const snap = ref<UsageOverviewView | null>(null);
const error = ref<UiError | null>(null);
const busy = ref(false);

async function load() {
  busy.value = true;
  try {
    snap.value = await api.usageOverview();
    error.value = null;
  } catch (e) {
    error.value = toUiError(e);
  } finally {
    busy.value = false;
  }
}

function nameOf(b: UsageBucketView) {
  return b.name ?? (b.key || "всего");
}

// ── бюджеты дома: объявляет ЧЕЛОВЕК ────────────────────────────────────────
// Без флагов показываем то, что действует. Правка — с причиной: числа уходят
// в декларацию дома (её читает движок перед стадией) и в историю с автором.
const editing = ref(false);
const bRun = ref("");
const bTask = ref("");
const bDay = ref("");
const bReason = ref("");
const bBusy = ref(false);
const bNote = ref<string | null>(null);
const bError = ref<UiError | null>(null);

watch(snap, (s) => {
  if (!s) return;
  bRun.value = s.limits.run === null ? "" : String(s.limits.run);
  bTask.value = s.limits.task === null ? "" : String(s.limits.task);
  bDay.value = s.limits.day === null ? "" : String(s.limits.day);
});

/** Пустое поле — «не трогать уровень», явный ноль — «без лимита». */
function level(raw: string): number | null {
  const t = raw.trim();
  if (t === "") return null;
  const n = Number(t);
  return Number.isFinite(n) && n >= 0 ? Math.trunc(n) : null;
}

async function applyBudgets() {
  bBusy.value = true;
  bError.value = null;
  bNote.value = null;
  try {
    const next = await api.usageBudgetSet(
      level(bRun.value), level(bTask.value), level(bDay.value), bReason.value,
    );
    bNote.value =
      "объявлено: прогон " + (next.run ?? "без лимита") +
      " · задача " + (next.task ?? "без лимита") +
      " · сутки " + (next.day ?? "без лимита") +
      " — записано в декларацию дома, следующий прогон уже считает по этим числам";
    bReason.value = "";
    editing.value = false;
    await load();
  } catch (e) {
    bError.value = toUiError(e);
  } finally {
    bBusy.value = false;
  }
}

onMounted(load);
</script>

<template>
  <section>
    <div class="rowflex" style="margin-bottom: 12px">
      <h2 style="margin: 0">Расход токенов</h2>
      <span v-if="snap" class="mono muted">
        лимиты: прогон {{ snap.limits.run ?? "без лимита" }} · задача
        {{ snap.limits.task ?? "без лимита" }} · сутки {{ snap.limits.day ?? "без лимита" }}
      </span>
      <div class="spacer" />
      <button v-if="snap && !editing" @click="editing = true">править бюджеты</button>
      <button :disabled="busy" @click="load">Обновить</button>
    </div>

    <!-- правка бюджетов: причина обязательна — это акт человека -->
    <div v-if="editing" class="budget-edit">
      <label>прогон <input v-model="bRun" inputmode="numeric" placeholder="не трогать" /></label>
      <label>задача <input v-model="bTask" inputmode="numeric" placeholder="не трогать" /></label>
      <label>сутки <input v-model="bDay" inputmode="numeric" placeholder="не трогать" /></label>
      <label class="why">причина
        <input v-model="bReason" placeholder="почему меняются лимиты — останется в истории" />
      </label>
      <button :disabled="bBusy || !bReason.trim()" @click="applyBudgets">
        {{ bBusy ? "записываю…" : "объявить" }}
      </button>
      <button :disabled="bBusy" @click="editing = false">отмена</button>
      <div class="muted hint">
        пусто — оставить как есть · 0 — без лимита · токены, не миллионы
      </div>
    </div>
    <div v-if="bError" class="errorbox">
      <span class="code">{{ bError.code }}</span>{{ bError.message }}
    </div>
    <div v-if="bNote" class="notice">{{ bNote }}</div>

    <div v-if="error" class="errorbox">
      <span class="code">{{ error.code }}</span>{{ error.message }}
    </div>

    <template v-if="snap">
      <!-- Суточный гейт: одна строка с цифрами (ratified OQ-1), не вопрос на каждую задачу. -->
      <div v-if="snap.day_gate" class="errorbox">{{ snap.day_gate }}</div>

      <div class="rowflex" style="gap: 24px; align-items: flex-start">
        <div>
          <h3 style="margin: 0 0 6px">Сутки</h3>
          <div class="mono">{{ tok(snap.day.totals.total_tokens) }} токенов</div>
          <div class="muted">
            вход {{ tok(snap.day.totals.prompt_tokens) }} · выход
            {{ tok(snap.day.totals.completion_tokens) }} ·
            {{ money(snap.day.totals.cost_usd, snap.day.totals.measured) }}
          </div>
          <div class="muted">
            прогонов {{ snap.day.totals.runs }} · расход неизвестен у
            {{ snap.day.totals.unknown }}
            <template v-if="snap.day.totals.cost_unknown > 0">
              · без цены {{ snap.day.totals.cost_unknown }}
            </template>
          </div>
        </div>
        <div>
          <h3 style="margin: 0 0 6px">Месяц</h3>
          <div class="mono">{{ tok(snap.month.totals.total_tokens) }} токенов</div>
          <div class="muted">
            вход {{ tok(snap.month.totals.prompt_tokens) }} · выход
            {{ tok(snap.month.totals.completion_tokens) }} ·
            {{ money(snap.month.totals.cost_usd, snap.month.totals.measured) }}
          </div>
          <div class="muted">
            прогонов {{ snap.month.totals.runs }} · расход неизвестен у
            {{ snap.month.totals.unknown }}
          </div>
        </div>
      </div>

      <!-- Прогноз: оценка с честной оговоркой; «данных мало» — не вымысел. -->
      <p class="muted" style="margin: 12px 0">
        <b>{{ snap.forecast.available ? "Прогноз" : "Прогноз недоступен" }}:</b>
        {{ snap.forecast.line }}
        <span class="mono muted">
          (прогонов с известным расходом за сутки: {{ snap.forecast.runs_used }}, порог
          {{ snap.forecast.needed_runs }})
        </span>
      </p>

      <h3>Топ-задачи по расходу за месяц</h3>
      <table v-if="snap.top_tasks.length" class="data">
        <thead>
          <tr>
            <th>Задача</th>
            <th>Токенов</th>
            <th>Стоимость</th>
            <th>Прогонов</th>
            <th>Неизвестно</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="t in snap.top_tasks" :key="t.key">
            <td data-label="Задача">
              <RouterLink :to="`/proto/task/${t.key}`" class="mono">{{ nameOf(t) }}</RouterLink>
            </td>
            <td data-label="Токенов" class="mono">{{ tok(t.total_tokens) }}</td>
            <td data-label="Стоимость" class="mono">{{ money(t.cost_usd, t.measured) }}</td>
            <td data-label="Прогонов" class="mono">{{ t.runs }}</td>
            <td data-label="Неизвестно" class="mono">{{ t.unknown }}</td>
          </tr>
        </tbody>
      </table>
      <p v-else class="muted">За текущий месяц прогонов не было — расход считать не из чего.</p>
    </template>
  </section>
</template>

<style scoped>
.budget-edit{display:flex;flex-wrap:wrap;gap:10px;align-items:flex-end;margin:0 0 12px;
  padding:10px 12px;border:1px solid #2a3542;border-radius:8px;background:#131a22}
.budget-edit label{display:flex;flex-direction:column;gap:4px;font-size:12px;color:#8b97a6}
.budget-edit label.why{flex:1 1 260px}
.budget-edit input{font:inherit;font-size:12px;padding:4px 8px;border-radius:6px;
  border:1px solid #2a3542;background:#0d1319;color:#e9eef4;min-width:110px}
.budget-edit .hint{flex-basis:100%;font-size:12px}
.notice{margin:0 0 12px;padding:8px 10px;border-radius:7px;border:1px solid rgba(62,207,142,.4);
  background:rgba(62,207,142,.07);color:#8fe3ba;font-size:12px}
</style>
