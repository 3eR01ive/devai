// Снимок «что идёт прямо сейчас» для шапки нового списка: один стор, один
// интервал, одно чтение `task.active` на всех подписчиков (та же дисциплина,
// что у секции ожидания в inbox.ts).
import { ref, watch } from "vue";
import { api, toUiError } from "./api";
import { pollMs } from "./settings";
import { streamActive, streamState } from "./stream";
import type { ActiveSnapshot, UiError } from "./types";

export const activeSnapshot = ref<ActiveSnapshot | null>(null);
export const activeError = ref<UiError | null>(null);

// Поток и опрос пишут в ОДИН стор: шапка не знает, откуда пришёл снимок, и
// показывает ровно то, что сервер отдал последним (REQ-SRV-06 AC4/AC5).
watch(streamActive, (snapshot) => {
  if (snapshot) {
    activeSnapshot.value = snapshot;
    activeError.value = null;
  }
});

let inflight: Promise<void> | null = null;
let timer: number | undefined;
let subscribers = 0;

export function refreshActive(): Promise<void> {
  if (inflight) return inflight;
  inflight = api
    .taskActive()
    .then((snap) => {
      activeSnapshot.value = snap;
      activeError.value = null;
    })
    .catch((e) => {
      activeError.value = toUiError(e);
    })
    .finally(() => {
      inflight = null;
    });
  return inflight;
}

export function subscribeActive(): () => void {
  subscribers += 1;
  if (subscribers === 1) {
    void refreshActive();
    // Пока сервер течёт подпиской, спрашивать «есть ли новое» нечего
    // (REQ-SRV-06 AC1): снимок приходит событием в `stream.ts`. Опрос
    // остаётся ровно на случай, когда потока нет или он оборвался, — и
    // тогда это видимый разрыв, а не тихий обход.
    timer = window.setInterval(() => {
      if (streamState.value === "live") return;
      void refreshActive();
    }, pollMs());
  }
  return () => {
    subscribers -= 1;
    if (subscribers === 0 && timer) {
      window.clearInterval(timer);
      timer = undefined;
    }
  };
}

export function resetActiveStoreForTests(): void {
  activeSnapshot.value = null;
  activeError.value = null;
  inflight = null;
  subscribers = 0;
  if (timer) {
    window.clearInterval(timer);
    timer = undefined;
  }
}
