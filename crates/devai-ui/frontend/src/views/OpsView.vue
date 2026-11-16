<script setup lang="ts">
// Опубликованный реестр операций (REQ-UI-02 AC2): панель, на которой видно,
// что каждая граница UI = запись api.registry класса Read. Оранжевой точкой
// помечены операции, которые этот клиент реально вызывает; Mutation-класс
// недоступен UI по построению (read-only база, OQ-UI-6).
import { onMounted, ref } from "vue";
import { api, toUiError } from "../api";
import StateChip from "../components/StateChip.vue";
import type { OpDescriptor, UiError } from "../types";

// Источник истины — ОПУБЛИКОВАННЫЙ реестр сервера (`api.registry`): экран
// перечисляет его же операции и не держит собственного списка прав.
const used = [
  "api.registry",
  "project.list", "project.get",
  "task.list", "task.get", "task.status", "task.progress", "task.dependencies",
  "task.report", "task.events", "task.decisions", "task.active",
  "artifact.list", "artifact.cat", "artifact.cat_text",
  "question.list",
  "exec.list", "exec.liveness",
  // Токены: карточка задачи, разрез по периоду и экран расхода (REQ-USG-*).
  "task.usage", "usage.summary", "usage.overview",
  "home.list", "home.projects_all", "home.tasks_all",
  // Раздел связок модели: один read-снимок и две записи (REQ-MS-07).
  "model.snapshot", "model.probe", "model.switch",
  // Registry-плоскость: управление реестром домов (не доменные мутации).
  "home.add", "home.set_enabled", "home.activate",
];

const ops = ref<OpDescriptor[]>([]);
const error = ref<UiError | null>(null);

async function load() {
  error.value = null;
  try {
    ops.value = await api.registryOperations();
  } catch (e) {
    error.value = toUiError(e);
  }
}
onMounted(load);
</script>

<template>
  <section>
    <div class="rowflex" style="margin-bottom: 12px">
      <h2 style="margin: 0">Операции API (api.registry)</h2>
      <div class="spacer" />
      <button @click="load">Обновить</button>
    </div>
    <div v-if="error" class="errorbox">
      <span class="code">{{ error.code }}</span>{{ error.message }}
    </div>
    <table class="data">
      <thead>
        <tr><th>Операция</th><th>Класс</th><th>Вход</th><th>Выход</th><th>Семантика</th></tr>
      </thead>
      <tbody>
        <tr v-for="o in ops" :key="o.name">
          <td data-label="Операция" data-mobile="title">
            <span class="mono">{{ o.name }}</span>
            <span v-if="used.includes(o.name)" title="вызывается devai-ui" style="color: var(--orange); font-weight: 700"> ●</span>
          </td>
          <td data-label="Класс" data-mobile="head"><StateChip :token="o.class.toUpperCase()" /></td>
          <td class="mono muted" data-label="Вход">{{ o.input }}</td>
          <td class="mono muted" data-label="Выход">{{ o.output }}</td>
          <td class="muted" data-label="Семантика">{{ o.description }}</td>
        </tr>
      </tbody>
    </table>
  </section>
</template>
