<script setup lang="ts">
// Платформа спрашивает человека — блок над шагами, потому что без ответа
// работа не двинется. Гейт вопроса читается по событию `question.raised`,
// а не по формулировке: слово в тексте — текст, адрес перехода — данные.
import { computed, ref, watch } from "vue";
import type { Question, WorkflowEvent } from "../types";
import { attemptTrip, GATE_ATTEMPT_LIMIT, GATE_REVIEW_RETURN, gateOf } from "./questions";
import { itemWord, type StatementReview } from "./statementReview";

const props = defineProps<{
  questions: Question[];
  events: WorkflowEvent[];
  busy?: string | null;
  /** Протокол проверки постановки: чек-лист и вопросы — поля, а не текст. */
  protocol?: StatementReview | null;
  /** Пункты текущего отчёта проверки: из них человек выбирает, что поедет
   *  в анализ. Вопрос «круг или подпись» без этого списка — вслепую. */
  findings?: { sev: string; ref: string; text: string }[];
}>();
const emit = defineEmits<{ (e: "answer", q: Question, text: string): void }>();

const open = computed(() => props.questions.filter((q) => q.status === "OPEN"));

/** Вопрос ГЕЙТА платформы (`gate=…` в контексте), а не вопрос постановщика:
 *  такой вопрос всегда говорит своим текстом. Протокол проверки постановки к
 *  нему отношения не имеет — раньше он подменял его вопросы своими, и человек
 *  видел «вопрос не о том». */
const isGateQuestion = (q: Question) => (q.context ?? "").trimStart().startsWith("gate=");

/** Протокол постановки показываем, только когда он и есть предмет вопроса:
 *  если открыт вопрос гейта, вердикт и чек-лист постановки — шум над ним
 *  (постановка уже подписана, спрашивают не о ней). */
const showProtocol = computed(
  () => !!props.protocol && !open.value.some(isGateQuestion),
);
const freeText = ref<Record<string, string>>({});
// Ответы по КАЖДОМУ вопросу протокола: платформа получает один текст, но
// человек отвечает по пунктам — «одно поле на всё» заставляло его самого
// нумеровать вопросы и следить, на что он не ответил.
const answers = ref<string[]>([]);
watch(
  () => props.protocol?.questions.length ?? 0,
  (n) => {
    answers.value = Array.from({ length: n }, (_, i) => answers.value[i] ?? "");
  },
  { immediate: true },
);
const answeredCount = computed(() => answers.value.filter((a) => a.trim()).length);
const canSendProtocol = computed(() => answeredCount.value > 0);

/** Склейка ответов: вопрос остаётся рядом с ответом, чтобы читалось без сверки. */
function composeAnswers(p: StatementReview): string {
  return p.questions
    .map((q, i) => ({ q, a: (answers.value[i] ?? "").trim() }))
    .filter((x) => x.a.length)
    .map((x, k) => `${k + 1}) ${x.q}\nОтвет: ${x.a}`)
    .join("\n\n");
}

/** Гейт круга: варианты вопроса — «вернуть в анализ» и «на подпись».
 *  Признак читаем по объявленным вариантам, а не по тексту вопроса. */
function isCycleGate(q: Question): boolean {
  const opts = (q.options ?? []).map((o) => o.trim().toLowerCase());
  return opts.some((o) => o.includes("на подпись")) && opts.some((o) => o.includes("в анализ"));
}

/** Отмеченные пункты по каждому вопросу: по умолчанию — все блокеры. */
const picks = ref<Record<string, number[]>>({});
function picked(qid: string): number[] {
  return picks.value[qid] ?? defaultPicks();
}
function defaultPicks(): number[] {
  return (props.findings ?? [])
    .map((f, i) => (/^blocker$/i.test(f.sev) ? i + 1 : 0))
    .filter((n) => n > 0);
}
watch(
  () => props.findings,
  () => {
    // Список пунктов пришёл позже вопроса — догоняем умолчание один раз.
    for (const q of open.value) {
      if (isCycleGate(q) && picks.value[q.id] === undefined) {
        picks.value = { ...picks.value, [q.id]: defaultPicks() };
      }
    }
  },
  { immediate: true, deep: true },
);
function togglePick(qid: string, n: number) {
  const cur = picked(qid);
  const next = cur.includes(n) ? cur.filter((x) => x !== n) : [...cur, n].sort((a, b) => a - b);
  picks.value = { ...picks.value, [qid]: next };
}
/** Ответ платформе: номера пунктов в её же нумерации отчёта. */
function sendCycle(q: Question) {
  const sel = picked(q.id);
  emit("answer", q, `вернуть в анализ ${sel.length ? sel.join(",") : "все"}`);
}

function sendProtocol(q: Question) {
  if (!props.protocol || !canSendProtocol.value) return;
  const text = composeAnswers(props.protocol);
  if (text) emit("answer", q, text);
}
const gate = (id: string) => gateOf(props.events, id);

function send(q: Question, text: string) {
  const value = text.trim();
  if (value) emit("answer", q, value);
}
</script>

<template>
  <div v-if="open.length" class="ask">
    <div class="ahead">платформа спрашивает · {{ open.length }}</div>

    <!-- протокол проверки: вердикт, чек-лист по пунктам, вопросы отдельно -->
    <div v-if="showProtocol && protocol" class="proto">
      <div class="pverdict" :class="protocol.verdict === 'APPROVED' ? 'ok' : 'no'">
        проверка постановки · {{ protocol.verdict === "APPROVED" ? "принята" : "есть вопросы" }}
      </div>
      <div v-if="protocol.human_paragraph" class="ppar">{{ protocol.human_paragraph }}</div>
      <div v-if="protocol.checklist.length" class="pchecks">
        <div v-for="c in protocol.checklist" :key="c.item" class="pcheck" :class="{ bad: !c.ok }">
          <span class="mk">{{ c.ok ? "✓" : "✗" }}</span>
          <span class="nm">{{ itemWord(c.item) }}</span>
          <span v-if="c.note" class="nt">{{ c.note }}</span>
        </div>
      </div>
      <div v-if="protocol.questions.length" class="pqs-h">
        что нужно решить · {{ protocol.questions.length }}
      </div>
    </div>
    <div v-for="q in open" :key="q.id" class="acard">
      <!-- если протокол разложен — сырой склеенный текст не дублируем:
           вердикт, чек-лист и вопросы уже выше -->
      <div v-if="!showProtocol" class="atext">{{ q.text }}</div>
      <div v-if="q.context && !showProtocol" class="actx">{{ q.context }}</div>

      <!-- предел попыток: платформа принимает ровно два слова из своего
           словаря — свободный текст тут гарантированный отказ -->
      <div v-if="gate(q.id) === GATE_ATTEMPT_LIMIT" class="abtns">
        <button class="a go" :disabled="busy === q.id" @click="send(q, 'продолжить')">Продолжить</button>
        <button class="a no" :disabled="busy === q.id" @click="send(q, 'остановить')">Остановить</button>
        <span class="ahint">
          <template v-if="attemptTrip(events, q.id)">
            {{ attemptTrip(events, q.id)!.role }} остановлен: {{ attemptTrip(events, q.id)!.attempt }}
            попыток из {{ attemptTrip(events, q.id)!.limit }} без прогресса ·
          </template>
          продолжить — дать ещё круг; остановить — дело остаётся у тебя
        </span>
      </div>

      <!-- ГЕЙТ КРУГА: человек выбирает, КАКИЕ пункты ревью поедут в анализ,
           и только он решает отправить на подпись. Дверей ровно две. -->
      <div v-else-if="isCycleGate(q)" class="acycle">
        <div class="acycle-list">
          <label
            v-for="(f, k) in (props.findings ?? [])"
            :key="k"
            class="acycle-item"
            :class="{ on: picked(q.id).includes(k + 1) }"
          >
            <input
              type="checkbox"
              :checked="picked(q.id).includes(k + 1)"
              @change="togglePick(q.id, k + 1)"
            />
            <span class="acycle-n">{{ k + 1 }}</span>
            <span v-if="f.sev" class="acycle-sev" :class="{ bad: !/minor|info/i.test(f.sev) }">{{ f.sev }}</span>
            <span v-if="f.ref" class="acycle-ref">{{ f.ref }}</span>
            <span class="acycle-text">{{ f.text }}</span>
          </label>
          <div v-if="!(props.findings ?? []).length" class="ahint">
            пунктов в отчёте нет — возврат в анализ пойдёт без выбранных замечаний
          </div>
        </div>
        <div class="abtns">
          <button
            class="a go"
            :disabled="busy === q.id"
            :title="'в анализ уйдут: ' + (picked(q.id).join(', ') || 'без пунктов')"
            @click="sendCycle(q)"
          >
            вернуть в анализ{{ picked(q.id).length ? ' · ' + picked(q.id).length : '' }}
          </button>
          <button class="a no" :disabled="busy === q.id" @click="send(q, 'на подпись')">
            на подпись
          </button>
          <span class="ahint">никто не нажат — задача просто стоит и ждёт тебя</span>
        </div>
      </div>

      <!-- протокол: свой ответ на КАЖДЫЙ вопрос, отправка одним актом -->
      <template v-else-if="showProtocol && protocol && protocol.questions.length">
        <div v-for="(pq, i) in protocol.questions" :key="i" class="pq">
          <div class="pq-t"><span class="pq-n">{{ i + 1 }}</span>{{ pq }}</div>
          <textarea v-model="answers[i]" rows="2" spellcheck="false"
                    placeholder="твой ответ на этот вопрос" />
        </div>
        <div class="abtns">
          <button class="a go" :disabled="busy === q.id || !canSendProtocol" @click="sendProtocol(q)">
            Ответить
          </button>
          <span class="ahint">{{ answeredCount }} из {{ protocol.questions.length }} с ответом</span>
        </div>
      </template>

      <!-- вопрос с ОБЪЯВЛЕННЫМИ вариантами: отвечают выбором, а не текстом.
           Раньше карточка давала свободное поле, платформа отказывала «выбери
           из сохранённых вариантов», а сами варианты были видны только в тексте
           ошибки (16.11, бюджет). -->
      <div v-else-if="(q.options ?? []).length" class="abtns">
        <button
          v-for="opt in q.options"
          :key="opt"
          class="a go"
          :disabled="busy === q.id"
          @click="send(q, opt)"
        >{{ opt }}</button>
        <span class="ahint">отвечать можно только этими словами — так платформа поймёт ответ</span>
      </div>

      <!-- прочие вопросы: свободный ответ -->
      <div v-else class="afree">
        <input v-model="freeText[q.id]" placeholder="ответ" spellcheck="false"
               @keydown.enter="send(q, freeText[q.id] ?? '')" />
        <button class="a" :disabled="busy === q.id || !(freeText[q.id] ?? '').trim()"
                @click="send(q, freeText[q.id] ?? '')">Ответить</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.ask{border:1px solid rgba(243,106,22,.55);border-radius:10px;background:rgba(243,106,22,.07);
  padding:10px 12px 11px;margin-bottom:12px}
.ahead{font-size:10.5px;letter-spacing:.1em;text-transform:uppercase;color:#ffa972;margin-bottom:8px}
.acard{border-top:1px solid rgba(243,106,22,.25);padding-top:8px;margin-top:8px}
.acard:first-of-type{border-top:0;padding-top:0;margin-top:0}
.atext{font-size:13px;line-height:1.5;color:#e7edf4;white-space:pre-wrap}
.actx{margin-top:3px;font-family:var(--mono);font-size:10.5px;color:#93a1b1;white-space:pre-wrap}
.abtns{display:flex;align-items:center;gap:8px;flex-wrap:wrap;margin-top:8px}
.afree{display:flex;gap:8px;margin-top:8px}
.afree input{flex:1;min-width:0;box-sizing:border-box;border:1px solid var(--p-line);border-radius:6px;
  background:#0b0e12;color:var(--p-ink);font-family:var(--sans);font-size:12.5px;padding:6px 9px}
.afree input:focus{outline:none;border-color:var(--p-human)}
.a{border-radius:6px;border:1px solid var(--p-line);background:#131a22;color:var(--p-ink);
  font-family:var(--sans);font-size:12.5px;padding:6px 13px;cursor:pointer}
.a.go{border-color:#3ecf8e;background:rgba(62,207,142,.2);color:#b6f2d5;font-weight:600}
.a.no{border-color:rgba(240,97,109,.75);background:rgba(240,97,109,.16);color:#f6bcc2}
.a:disabled{opacity:.45;cursor:not-allowed}
.ahint{font-size:10.5px;color:#93a1b1}

/* Протокол проверки постановки: поля, а не свободный текст. */
.proto{margin:2px 0 10px;border:1px solid var(--p-line);border-radius:9px;
  background:#0f141a;padding:10px 12px}
.pverdict{font-size:10.5px;letter-spacing:.09em;text-transform:uppercase;margin-bottom:7px}
.pverdict.ok{color:var(--p-pass)}
.pverdict.no{color:#ffa972}
.ppar{font-size:12.5px;line-height:1.55;color:#d7e0ea;margin-bottom:8px;white-space:pre-wrap}
.pchecks{display:flex;flex-direction:column;gap:3px;margin-bottom:8px}
.pcheck{display:flex;gap:8px;align-items:baseline;font-size:12px;color:#cfd9e4}
.pcheck .mk{flex:none;width:12px;color:var(--p-pass)}
.pcheck.bad .mk{color:var(--p-stop)}
.pcheck.bad .nm{color:#f2bcc2}
.pcheck .nm{flex:none;min-width:150px}
.pcheck .nt{color:var(--p-dim);font-size:11.5px}
.pqs-h{font-size:10.5px;letter-spacing:.09em;text-transform:uppercase;color:#93a1b1;margin-bottom:4px}
.pqs ol{margin:0;padding-left:18px;font-size:12.5px;line-height:1.55;color:#e2e9f1}
.pqs li{margin-bottom:3px}
.araw summary{cursor:pointer;font-size:10.5px;color:var(--p-dim2);margin-bottom:4px}
.araw[open] summary{color:var(--p-dim)}

/* Ответ по каждому вопросу протокола: вопрос с номером, под ним поле. */
.pq{margin-bottom:8px}
.pq-t{display:flex;gap:7px;font-size:12.5px;line-height:1.5;color:#e2e9f1;margin-bottom:4px}
.pq-n{flex:none;width:16px;color:#93a1b1;font-family:var(--mono);font-size:11px;padding-top:2px}
.pq textarea{width:100%;box-sizing:border-box;resize:vertical;min-height:44px;
  border:1px solid var(--p-line);border-radius:6px;background:#16202b;color:#f0f5fa;
  font-family:var(--sans);font-size:12.5px;line-height:1.5;padding:7px 9px}
.pq textarea::placeholder{color:#63707f}
.pq textarea:focus{outline:none;border-color:var(--p-human);background:#18242f}
</style>
