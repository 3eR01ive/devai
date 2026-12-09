import { defineConfig } from "vitest/config";
import vue from "@vitejs/plugin-vue";

// Tauri expects a fixed dev port (devUrl in tauri.conf.json); production
// build output is served from `frontend/dist` through the custom protocol,
// so asset paths must stay relative.
// Собранные теги Vite помечает `crossorigin`: браузер загружает их в режиме
// CORS. Своя схема Tauri (`http://tauri.localhost`) на телефоне не отдаёт
// CORS-заголовки, и модуль просто не исполняется — экран остаётся с текстом
// «загружается…» (живой факт 26.11: страница отрисовалась, приложение не
// поднялось). Атрибут снимаем: свой origin, CORS-режим не нужен.
const dropCrossorigin = () => ({
  name: "devai-drop-crossorigin",
  enforce: "post" as const,
  transformIndexHtml(html: string) {
    // `crossorigin` снимаем (CORS-режим своя схема не обслуживает), а
    // `type="module"` меняем на обычный скрипт: сборка идёт одним IIFE.
    return html.replace(/ crossorigin/g, "").replace(/type="module"/g, "defer");
  },
});

export default defineConfig({
  plugins: [vue(), dropCrossorigin()],
  base: "./",
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
  },
  build: {
    target: "es2021",
    // Сборка ОДНИМ классическим скриптом, без ES-модулей: webview на телефоне
    // (своя схема Tauri) отдаёт файл без module-типа, и браузер молча
    // отказывается исполнять модуль — страница остаётся с текстом «загружается…»
    // при живом JavaScript (живой факт 26.11).
    rollupOptions: {
      output: {
        format: "iife",
        inlineDynamicImports: true,
      },
    },
  },
  // Компонентные тесты шаблонов (R4 QA-возврата): jsdom даёт localStorage
  // (настройки интервала) и DOM; IPC-слой в тестах замокан.
  test: {
    environment: "jsdom",
    setupFiles: ["src/__tests__/setup.ts"],
    include: ["src/__tests__/**/*.test.ts"],
  },
});
