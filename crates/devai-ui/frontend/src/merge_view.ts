// Чистые правила экрана вливания (task 01a1a40a, REQ-MM-08): что можно
// нажать и какими словами это сказано. Компонент только раскладывает; здесь —
// ни DOM, ни вызовов, чтобы правила проверялись тестами без окна.
//
// СЛОВ БОЛЬШЕ НЕТ: статус, класс и причина недоступной кнопки приходят из
// операции чтения готовыми (`status_word`, `class_word`, `button.reason`), и
// окно печатает их как есть. Своя копия словаря жила здесь до ревью R1 и уже
// разошлась с консолью (READY: «готова» против «готовится» — mt/dry,
// corr/spec-fidelity). Здесь остались только правила ЭКРАНА, которых у сервера
// нет: обрезка точки и требование причины у подписи.
import type { MergePreviewView, MergeQueueRow } from "./types";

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

/**
 * Кнопка «влить»: одно удержание делает подпись и вливание. Почему подписать
 * нельзя — говорит СЕРВЕР (`sign_block`, то же правило, которым отказывает и
 * сама подпись); окно добавляет только своё требование — причину, без которой
 * подпись не выдаётся (REQ-MM-09). Подписанный набор не подписывается второй
 * раз: он сразу вливается, и `sign_block` про него не спрашивается.
 */
export function applyGate(
  v: MergePreviewView,
  rationale: string,
): { enabled: boolean; why: string | null } {
  if (v.run.status !== "SIGNED" && v.sign_block) {
    return { enabled: false, why: v.sign_block };
  }
  if (!rationale.trim()) {
    return { enabled: false, why: "напишите причину — она останется в истории вливания" };
  }
  return { enabled: true, why: null };
}

/** Строка очереди: что человек читает до подготовки. */
export function queueLine(row: MergeQueueRow): string {
  const start = row.start_point ? shortSha(row.start_point) : "—";
  return `${row.name} — ${row.branch} · ${row.status_word} · от ${start}`;
}

/** Есть ли в очереди хоть одна строка, которую можно попробовать уложить. */
export function hasWork(rows: MergeQueueRow[]): boolean {
  return rows.some((row) => row.status !== "MERGED" && row.status !== "STOPPED");
}
