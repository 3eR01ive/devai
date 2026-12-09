import { createApp } from "vue";
import App from "./App.vue";
import { router } from "./router";
import { installScrollMemoryInDocument } from "./scrollMemory";
import { invoke } from "./api";
import "./styles.css";
// Подсветка кода: тема и нумерация строк (вставки кода в карточке задачи).
import "prismjs/themes/prism-tomorrow.css";
import "prismjs/plugins/line-numbers/prism-line-numbers.css";

// Токен приглашения живёт в адресе РОВНО один раз: сервер обменял его на
// HttpOnly-cookie ещё при загрузке страницы (src/lan.rs). Убираем его из
// адресной строки и истории, чтобы он не оставался на виду.
const landing = new URL(window.location.href);
if (landing.searchParams.has("token")) {
  landing.searchParams.delete("token");
  const clean = landing.pathname + (landing.search ? landing.search : "") + landing.hash;
  window.history.replaceState(null, "", clean);
}

// Если страница не поднялась, экран обязан СКАЗАТЬ почему: пустое полотно
// не отличить от «ещё грузится», и человек остаётся без выхода (живой случай
// 26.11 на телефоне: белый экран вместо приложения).
function showBootFailure(reason: unknown) {
  const host = document.getElementById("app");
  if (!host) return;
  const text = reason instanceof Error ? `${reason.name}: ${reason.message}` : String(reason);
  host.innerHTML =
    '<div style="padding:24px;font:14px/1.5 system-ui;color:#e9eef4;background:#0c0f13;min-height:100vh">' +
    '<h2 style="margin:0 0 8px;color:#f36a16">интерфейс не запустился</h2>' +
    '<div style="color:#8b97a6">это ошибка самой страницы, а не машины</div>' +
    '<pre style="white-space:pre-wrap;margin-top:12px;color:#f0616d">' +
    text.replace(/[<>&]/g, (c) => ({ "<": "&lt;", ">": "&gt;", "&": "&amp;" })[c] as string) +
    "</pre></div>";
}
window.addEventListener("error", (e) => showBootFailure(e.error ?? e.message));
window.addEventListener("unhandledrejection", (e) => showBootFailure(e.reason));
// Монтирование ждёт разметку. Если скрипт исполнился раньше, чем разобран
// `<div id="app">`, Vue отрисует пустоту и экран останется с заглушкой —
// именно это и случилось на телефоне (живой факт 26.11). Поэтому монтируем по
// готовности документа, а не «когда исполнились».
function mountApp() {
  createApp(App).use(router).mount("#app");
  (window as unknown as { __DEVAI_BOOT__?: string }).__DEVAI_BOOT__ = "mounted";
  // Снимок состояния страницы в лог машины: без devtools это единственный
  // способ увидеть, что реально нарисовано.
  const snapshot = (when: string) => {
    const app = document.getElementById("app");
    void invoke("debug_note", {
      text:
        `${when} hash=${location.hash} boot=${(window as unknown as { __DEVAI_BOOT__?: string }).__DEVAI_BOOT__} ` +
        `appChildren=${app?.children.length ?? -1} html=${(app?.innerHTML || "").length} ` +
        `dom=${(app?.innerHTML || "").replace(/\s+/g, " ").slice(0, 400)}`,
    }).catch(() => {});
  };
  setTimeout(() => snapshot("t1.5"), 1500);
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", () => {
    try {
      mountApp();
    } catch (e) {
      showBootFailure(e);
    }
  });
} else {
  try {
    mountApp();
  } catch (e) {
    showBootFailure(e);
  }
}

// Прокрутка окна одна на все экраны (styles.css:110-117). Память по экранам
// подключается после первой отрисовки оболочки — к контейнеру, помеченному в
// разметке: без неё место списка задач «переезжало» в открытую карточку.
installScrollMemoryInDocument(router);
