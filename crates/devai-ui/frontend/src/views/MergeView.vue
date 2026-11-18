<script setup lang="ts">
// Экран вливания (task 01a1a40a, REQ-MM-08): очередь принятых веток, готовая
// подготовка в ОТДЕЛЬНОМ дереве, человеческое пояснение по каждому
// столкновению, файлы и диффы и ОДНА кнопка «влить» — удержанием, как все
// человеческие акты окна. Окно ничего не решает: класс, объяснение и
// доступность кнопки приходят из операций чтения.
import { computed, onMounted, ref } from "vue";
import { api, toUiError } from "../api";
import { useHoldToConfirm } from "../components/signature/useHoldToConfirm";
import {
  applyGate,
  hasWork,
  queueLine,
  shortSha,
  totalsLine,
} from "../merge_view";
import type { MergePreviewView, MergeQueueView, UiError } from "../types";

const workspace = ref("");
const queue = ref<MergeQueueView | null>(null);
const view = ref<MergePreviewView | null>(null);
const error = ref<UiError | null>(null);
const busy = ref<"queue" | "prepare" | "answer" | "apply" | null>(null);
const note = ref<string | null>(null);
/** Причина обязательна: она уходит в строку решения подписи. */
const rationale = ref("");
/** Ответы на смысловые остановки: задача → выбранное прочтение. */
const answers = ref<Record<string, string>>({});

const gate = computed(() =>
  view.value
    ? applyGate(view.value, rationale.value)
    : { enabled: false, why: "набор ещё не подготовлен" },
);

async function loadQueue() {
  busy.value = "queue";
  error.value = null;
  try {
    queue.value = await api.mergeQueue(workspace.value);
    note.value = queue.value.note;
  } catch (e) {
    error.value = toUiError(e);
  } finally {
    busy.value = null;
  }
}

async function prepare() {
  busy.value = "prepare";
  error.value = null;
  try {
    const prepared = await api.mergePrepare(workspace.value);
    // Подготовка отдаёт статусы, показ — файлы и диффы: два чтения, ни одного
    // пересчёта в окне.
    view.value = await api.mergeShow(prepared.run.id);
    note.value = prepared.reused
      ? "тот же набор уже был подготовлен — он показан без второго прогона"
      : prepared.note;
  } catch (e) {
    error.value = toUiError(e);
  } finally {
    busy.value = null;
  }
}

async function show(run: string) {
  busy.value = "queue";
  error.value = null;
  try {
    view.value = await api.mergeShow(run);
  } catch (e) {
    error.value = toUiError(e);
  } finally {
    busy.value = null;
  }
}

async function answer(taskId: string) {
  const chosen = answers.value[taskId];
  if (!view.value || !chosen) return;
  busy.value = "answer";
  error.value = null;
  try {
    await api.mergeAnswer(view.value.run.id, taskId, chosen);
    view.value = await api.mergeShow(view.value.run.id);
    note.value = "ответ записан; пересоберите предпросмотр, чтобы увидеть исполненный выбор";
  } catch (e) {
    error.value = toUiError(e);
  } finally {
    busy.value = null;
  }
}

/** Одно удержание = подпись (если её ещё нет) и вливание подписанного набора. */
async function signAndApply() {
  if (!view.value) return;
  busy.value = "apply";
  error.value = null;
  try {
    let run = view.value.run.id;
    if (view.value.run.status !== "SIGNED") {
      await api.mergeSign(run, rationale.value.trim());
    }
    view.value = await api.mergeApply(run, rationale.value.trim());
    note.value = `влито: основная ветка «${view.value.base_ref}» теперь @ ${shortSha(
      view.value.preview_head,
    )}`;
    rationale.value = "";
    queue.value = await api.mergeQueue(workspace.value);
  } catch (e) {
    error.value = toUiError(e);
  } finally {
    busy.value = null;
  }
}

const { holding, progress, start, move, release } = useHoldToConfirm(
  () => gate.value.enabled && busy.value === null,
  () => void signAndApply(),
);

onMounted(async () => {
  // Экран открывается на том же доме, что и остальное окно: путь репозитория
  // оператор называет один раз, и он остаётся в поле.
  if (workspace.value.trim()) await loadQueue();
});
</script>

<template>
  <section class="merge-page">
    <div class="rowflex" style="margin-bottom: 10px">
      <h2 style="margin: 0">Вливание</h2>
      <input
        v-model="workspace"
        class="mono"
        style="min-width: 380px"
        placeholder="путь к репозиторию, чья текущая ветка — основная"
      />
      <button :disabled="busy !== null || !workspace.trim()" @click="loadQueue">
        {{ busy === "queue" ? "читаю…" : "Очередь" }}
      </button>
      <button :disabled="busy !== null || !workspace.trim()" @click="prepare">
        {{ busy === "prepare" ? "укладываю…" : "Подготовить к вливанию" }}
      </button>
      <div class="spacer" />
      <button v-if="view" :disabled="busy !== null" @click="show(view.run.id)">Обновить</button>
    </div>

    <div v-if="error" class="errorbox">
      <span class="code">{{ error.code }}</span>{{ error.message }}
    </div>
    <div v-if="note" class="muted" data-testid="merge-note">{{ note }}</div>

    <!-- очередь: что платформа собирается уложить и в каком порядке -->
    <div v-if="queue" class="merge-queue" data-testid="merge-queue">
      <div class="muted">
        {{ queue.repo }} · основная ветка «{{ queue.base_ref }}» @
        {{ shortSha(queue.base_head) }} · строк: {{ queue.rows.length }}
      </div>
      <div v-if="queue.cycle" class="errorbox">
        <span class="code">merge_cycle</span>{{ queue.cycle }}
      </div>
      <div v-for="row in queue.rows" :key="row.task_id" class="merge-row">
        <span>{{ queueLine(row) }}</span>
        <span v-if="row.status === 'MERGED' || row.status === 'STOPPED'">
          <button :disabled="busy !== null || !view" @click="view && show(view.run.id)">разбор</button>
        </span>
        <div v-if="row.reason" class="muted">{{ row.reason }}</div>
      </div>
      <div v-if="!hasWork(queue.rows) && queue.rows.length === 0" class="muted">
        в очереди нет принятых задач с невлитой работой
      </div>
      <div v-if="queue.unavailable.length > 0" class="merge-unavailable">
        <b>вне очереди — работа не вливается:</b>
        <div v-for="row in queue.unavailable" :key="row.task_id" class="muted">
          {{ row.name }} — {{ row.branch }}: {{ row.reason }}
        </div>
      </div>
    </div>

    <!-- подготовленный набор: дерево, пояснения, диффы, кнопка -->
    <div v-if="view" class="merge-preview" data-testid="merge-preview">
      <div class="rowflex">
        <span class="mono muted">
          набор {{ shortSha(view.run.id) }} · {{ view.run_status_word }} · {{ totalsLine(view) }}
        </span>
        <div class="spacer" />
      </div>
      <div class="muted">
        основная ветка «{{ view.base_ref }}» @ {{ shortSha(view.base_head) }} — не сдвинута
        подготовкой · дерево: <span class="mono">{{ view.preview_dir }}</span>
        (ветка {{ view.run.preview_branch }} @ {{ shortSha(view.preview_head) }})
      </div>
      <div v-if="view.preview_head_error" class="errorbox">
        <span class="code">merge_git</span>точка подготовленного дерева не прочитана:
        {{ view.preview_head_error }}
      </div>

      <div v-for="c in view.items" :key="c.task_id" class="merge-case" :data-status="c.status">
        <div class="merge-case-head">
          <b>{{ c.name }}</b>
          <span class="muted">
            {{ c.class_word }} · {{ c.status_word
            }}<template v-if="c.template"> · шаблон «{{ c.template }}»</template>
          </span>
          <span v-if="c.probed_against" class="mono muted">
            класс против {{ shortSha(c.probed_against) }}
          </span>
        </div>
        <div>{{ c.explanation }}</div>
        <div v-for="f in c.files" :key="f.path" class="merge-file">
          <span class="mono">{{ f.path }}</span>
          <span class="muted"> ({{ f.status }})</span>
          <div v-if="f.diff_error" class="muted">дифф не прочитан: {{ f.diff_error }}</div>
          <details v-else-if="f.diff">
            <summary class="muted">показать дифф</summary>
            <pre class="mono diff">{{ f.diff }}</pre>
          </details>
        </div>

        <!-- смысловая остановка: человеческий выбор из ОБЪЯВЛЕННЫХ прочтений -->
        <div v-if="c.status === 'STOPPED' && c.question && c.question.status === 'OPEN'" class="merge-answer">
          <div><b>{{ c.question.text }}</b></div>
          <div v-if="c.question.context" class="muted">{{ c.question.context }}</div>
          <label v-for="option in c.question.options" :key="option">
            <input v-model="answers[c.task_id]" type="radio" :value="option" :name="c.task_id" />
            {{ option }}
          </label>
          <button
            :disabled="busy !== null || !answers[c.task_id]"
            @click="answer(c.task_id)"
          >
            {{ busy === "answer" ? "записываю…" : "ответить" }}
          </button>
        </div>
        <div v-else-if="c.status === 'STOPPED' && c.question" class="muted">
          ответ записан: {{ c.question.answer }}
        </div>
      </div>

      <div class="merge-checks">
        <div class="muted">проверки:</div>
        <div v-if="view.checks.length === 0" class="muted">
          не объявлены — подпись недоступна, пока гейт не объявлен
        </div>
        <div v-for="check in view.checks" :key="check.name">
          {{ check.name }} — {{ check.ok ? "зелено" : "красно" }} (код {{ check.exit_code }})
          <div v-if="!check.ok && check.tail" class="muted mono">{{ check.tail }}</div>
        </div>
      </div>

      <div class="merge-action">
        <input
          v-model="rationale"
          placeholder="почему вы вливаете этот набор — причина останется в истории"
          style="flex: 1"
        />
        <button
          class="hold"
          :class="{ holding: holding === 'merge' }"
          :disabled="!gate.enabled || busy !== null"
          :title="gate.why ?? ''"
          @pointerdown="start('merge', $event)"
          @pointermove="move($event)"
          @pointerup="release"
          @pointerleave="release"
        >
          <span class="hold-fill" :style="{ width: `${Math.round(progress * 100)}%` }" />
          <span class="hold-label">
            {{ view.run.status === "SIGNED" ? "влить подписанный набор" : view.button.label }}
          </span>
        </button>
      </div>
      <div class="muted hint">
        <template v-if="gate.why">{{ gate.why }}</template>
        <template v-else>удержите кнопку — одно движение подписывает и вливает</template>
      </div>
    </div>
  </section>
</template>

<style scoped>
.merge-page {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.merge-row,
.merge-case {
  padding: 6px 0;
  border-bottom: 1px solid var(--line, #2a2a2a);
}
.merge-case-head {
  display: flex;
  gap: 10px;
  align-items: baseline;
}
.merge-file {
  padding: 4px 0 0 10px;
}
.merge-answer {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 6px 0 0 10px;
}
.merge-action {
  display: flex;
  gap: 8px;
  align-items: center;
  padding-top: 8px;
}
.hold {
  position: relative;
  overflow: hidden;
  min-width: 220px;
}
.hold-fill {
  position: absolute;
  inset: 0 auto 0 0;
  background: rgba(120, 200, 140, 0.35);
  pointer-events: none;
}
.hold-label {
  position: relative;
}
.diff {
  max-height: 240px;
  overflow: auto;
  white-space: pre-wrap;
}
</style>
