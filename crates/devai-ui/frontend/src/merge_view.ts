// Чистые правила экрана вливания (task 01a1a40a, REQ-MM-08): что можно
// нажать и какими словами это сказано. Компонент только раскладывает; здесь —
// ни DOM, ни вызовов, чтобы правила проверялись тестами без окна.
import type { MergePreviewView, MergeQueueRow, MergeRunQuestion } from "./types";

/** Класс случая словами — оператор читает, а не разбирает токены. */
export function classWord(cls: string | null): string {
  switch (cls) {
    case null:
      return "не ставился";
    case "clean":
      return "без столкновений";
    case "mechanical":
      return "механическое";
    case "semantic":
      return "смысловое";
    // Неизвестный класс — это НЕ «класс не назначался»: иначе новый класс
    // спрятался бы за честным отсутствием (log/completeness).
    default:
      return "неизвестный класс";
  }
}

/** Статус строки/случая словами. */
export function statusWord(status: string): string {
  switch (status) {
    case "WAITING":
      return "ждёт";
    case "READY":
      return "готова";
    case "PREPARED":
      return "подготовлено";
    case "MERGED":
      return "влито";
    case "STOPPED":
      return "остановлено";
    case "SIGNED":
      return "подписано";
    case "APPLIED":
      return "влито";
    case "ANSWERED":
      return "ответ получен";
    case "NEEDS_REBUILD":
      return "нужна пересборка";
    default:
      return status.toLowerCase();
  }
}

export function shortSha(sha: string | null | undefined): string {
  if (!sha) return "—";
  return sha.slice(0, 8);
}

/** Итог набора одной строкой: влито / подготовлено / остановлено / ждёт. */
export function totalsLine(v: MergePreviewView): string {
  const t = v.totals;
  const parts = [
    `влито ${t.merged}`,
    `подготовлено ${t.prepared}`,
    `остановлено ${t.stopped}`,
    `ждёт ${t.waiting}`,
  ];
  if (t.unavailable > 0) parts.push(`без ветки ${t.unavailable}`);
  return parts.join(" · ");
}

export function redChecks(v: MergePreviewView): string[] {
  return v.checks.filter((check) => !check.ok).map((check) => check.name);
}

/** Почему подпись недоступна, словами; `null` — доступна. */
export function signBlock(v: MergePreviewView): string | null {
  if (v.run.status !== "PREPARED") {
    return `набор в состоянии «${statusWord(v.run.status)}» — подписать можно только подготовленный`;
  }
  if (v.totals.prepared === 0) return "нечего подписывать: все строки остановлены";
  if (v.checks.length === 0) return "проверки не объявлены — подпись недоступна, пока гейт не объявлен";
  const red = redChecks(v);
  if (red.length > 0) return `не зелёные проверки: ${red.join(", ")}`;
  return null;
}

/**
 * Кнопка «влить»: одно удержание делает подпись и вливание. Доступна только
 * когда сервер называет набор подписываемым И оператор написал причину —
 * подпись без причины не выдаётся (REQ-MM-09).
 */
export function applyGate(
  v: MergePreviewView,
  rationale: string,
): { enabled: boolean; why: string | null } {
  if (v.run.status === "SIGNED") {
    return rationale.trim()
      ? { enabled: true, why: null }
      : { enabled: false, why: "напишите причину — она останется в истории вливания" };
  }
  const block = signBlock(v);
  if (block) return { enabled: false, why: block };
  if (!rationale.trim()) {
    return { enabled: false, why: "напишите причину — она останется в истории вливания" };
  }
  return { enabled: true, why: null };
}

/** Варианты ответа на смысловую остановку — те, что объявил сервер. */
export function answerOptions(question: MergeRunQuestion): string[] {
  return question.options.slice();
}

/** Строка очереди: что человек читает до подготовки. */
export function queueLine(row: MergeQueueRow): string {
  const start = row.start_point ? shortSha(row.start_point) : "—";
  return `${row.name} — ${row.branch} · ${statusWord(row.status)} · от ${start}`;
}

/** Есть ли в очереди хоть одна строка, которую можно попробовать уложить. */
export function hasWork(rows: MergeQueueRow[]): boolean {
  return rows.some((row) => row.status !== "MERGED" && row.status !== "STOPPED");
}
