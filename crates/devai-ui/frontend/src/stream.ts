// Подписка на поток сервера (REQ-SRV-06): окно и телефон не спрашивают «есть
// ли новое» — сервер сам присылает снимок прогона и активных работ, а клиент
// только раскладывает пришедшее по сторам.
//
// Адрес потока принадлежит СЕРВЕРУ: в окне его публикует команда `stream_url`
// (взятый из `demon.json`, который пишет сам сервер при старте), на телефоне —
// тот же путь относительным `./events` машины. Нет сервера — потока нет, и
// стор просто остаётся пустым: клиент не изобретает состояние сам.
//
// Разрыв связи — видимый факт (`streamState = "broken"`), а не тихое
// устаревшее «всё живо»: подписка восстанавливается, а до восстановления
// экраны честно показывают, что поток стоит.
import { ref } from "vue";
import { invoke, isRpcTransport, toUiError } from "./api";
import type { ActiveSnapshot, LiveWorktreeView, ProgressView, UiError } from "./types";

export type StreamState = "off" | "live" | "broken";

/// Снимок, который сейчас течёт с сервера (null — потока нет).
export const streamState = ref<StreamState>("off");
/// Активные работы из последнего снимка — шапка списка рисует их без запроса.
export const streamActive = ref<ActiveSnapshot | null>(null);
/// Прогресс задачи, на которую открыта подписка (карточка рисует его без
/// перечитывания).
export const streamProgress = ref<ProgressView | null>(null);
/// Рабочее дерево той же задачи — из ТОГО ЖЕ снимка (REQ-SRV-06 AC5): карточка
/// не спрашивает git по таймеру, она рисует то, что сервер уже прочитал.
export const streamWorkspace = ref<LiveWorktreeView | null>(null);
/// Задача, о которой сейчас идёт поток (null — снимок без задачи).
export const streamTask = ref<string | null>(null);
/// Почему поток стоит — для честной пометки на экране.
export const streamBreak = ref<UiError | null>(null);

const RECONNECT_MS = 3000;

let source: EventSource | null = null;
let wanted: string | null = null;
let opened = false;
let timer: number | undefined;

function closeSource(): void {
  if (source) {
    source.close();
    source = null;
  }
}

function scheduleReconnect(): void {
  if (typeof window === "undefined") return;
  if (timer !== undefined) window.clearTimeout(timer);
  timer = window.setTimeout(() => {
    timer = undefined;
    void connect();
  }, RECONNECT_MS);
}

/// Адрес потока: сервер публикует его сам. `null` — сервера нет (записи нет);
/// испорченная запись сервера бросает ошибку — это ДРУГОЙ факт, и экран
/// показывает его, а не «потока нет» (rl/error-handling).
async function streamBase(): Promise<string | null> {
  if (isRpcTransport()) return "./events";
  return await invoke<string | null>("stream_url");
}

async function connect(): Promise<void> {
  if (typeof EventSource === "undefined") {
    // Среда без EventSource (jsdom в тестах) — потока нет, экраны читают
    // операциями как раньше. Это не ошибка и не «тихий обход сервера».
    streamState.value = "off";
    return;
  }
  let base: string | null;
  try {
    base = await streamBase();
  } catch (e) {
    // Запись сервера есть, но не читается: честный разрыв с причиной, а не
    // пустой поток, будто сервера нет.
    streamState.value = "broken";
    streamBreak.value = toUiError(e);
    scheduleReconnect();
    return;
  }
  if (!base) {
    streamState.value = "off";
    streamBreak.value = null;
    return;
  }
  closeSource();
  const address = wanted
    ? `${base}${base.includes("?") ? "&" : "?"}task=${encodeURIComponent(wanted)}`
    : base;
  let next: EventSource;
  try {
    next = new EventSource(address, { withCredentials: isRpcTransport() });
  } catch (e) {
    streamState.value = "broken";
    streamBreak.value = toUiError(e);
    scheduleReconnect();
    return;
  }
  source = next;
  next.addEventListener("snapshot", (event) => {
    const message = event as MessageEvent<string>;
    let payload: {
      task?: string | null;
      progress?: ProgressView | null;
      workspace?: LiveWorktreeView | null;
      active?: ActiveSnapshot | null;
      error?: { code?: string; message?: string } | null;
    };
    try {
      payload = JSON.parse(message.data) as typeof payload;
    } catch {
      // Повреждённый снимок — это РАЗРЫВ, а не «нет нового»: прошлое
      // состояние нельзя оставлять помеченным live (rl/error-handling).
      streamState.value = "broken";
      streamBreak.value = {
        code: "stream_payload",
        message: "снимок сервера не разобрался — показываю разрыв, а не устаревшее",
      };
      closeSource();
      scheduleReconnect();
      return;
    }
    streamState.value = "live";
    streamBreak.value = null;
    if (payload.active) streamActive.value = payload.active;
    if (payload.progress && payload.task === streamTask.value) {
      streamProgress.value = payload.progress;
    }
    if (payload.workspace && payload.task === streamTask.value) {
      streamWorkspace.value = payload.workspace;
    }
    if (payload.error) {
      streamBreak.value = {
        code: payload.error.code ?? "stream",
        message: payload.error.message ?? "сервер не отдал снимок",
      };
    }
  });
  next.addEventListener("bye", (event) => {
    // Штатная остановка сервера: поток закрылся с причиной, и клиент это
    // помечает, а не выдаёт последнюю картинку за текущую.
    const message = event as MessageEvent<string>;
    let reason = "сервер штатно остановлен";
    let code = "no_server";
    try {
      const data = JSON.parse(message.data) as { reason?: string; code?: string };
      reason = data.reason ?? reason;
      code = data.code ?? code;
    } catch {
      // payload не разобрался — остаётся фраза по умолчанию
    }
    streamState.value = "broken";
    streamBreak.value = { code, message: reason };
    closeSource();
  });
  next.addEventListener("error", () => {
    // Оборванная связь: помечаем разрыв и пробуем снова — клиент получает
    // свежий снимок, а не показывает устаревшее за текущее.
    streamState.value = "broken";
    streamBreak.value = {
      code: "stream_unreachable",
      message: "поток сервера оборвался — переподключаюсь",
    };
    closeSource();
    scheduleReconnect();
  });
}

/// Открыть (или переоткрыть) подписку: `task` — карточка, о которой нужен
/// прогресс; `null` — только активные работы.
export async function openStream(task: string | null): Promise<void> {
  wanted = task;
  if (task !== streamTask.value) {
    streamProgress.value = null;
    streamWorkspace.value = null;
  }
  streamTask.value = task;
  opened = true;
  await connect();
}

/// Закрыть подписку (уход со страницы, выход из окна).
export function closeStream(): void {
  opened = false;
  wanted = null;
  streamTask.value = null;
  if (typeof window !== "undefined" && timer !== undefined) {
    window.clearTimeout(timer);
    timer = undefined;
  }
  closeSource();
  streamState.value = "off";
}

export function streamIsOpen(): boolean {
  return opened;
}

/// Только для тестов: сброс стора и подписки.
export function resetStreamForTests(): void {
  closeStream();
  streamActive.value = null;
  streamProgress.value = null;
  streamWorkspace.value = null;
  streamBreak.value = null;
}
