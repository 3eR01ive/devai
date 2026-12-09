// Путь задачи в СПИСКЕ: текущий шаг оранжевый, и у идущей задачи он дышит.
// Прецедент 16.11: в списке «где мы» не подсвечивалось вовсе — ядро помечает
// `current` только когда позиция задачи сама стадия, а у задачи в REWORK или
// BLOCKED текущего не было.
import { mount, flushPromises } from "@vue/test-utils";
import { describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  tasksList: vi.fn(),
  taskProgress: vi.fn(),
  taskUsage: vi.fn(),
  taskNew: vi.fn(),
  taskActive: vi.fn(),
  projectsList: vi.fn(),
  push: vi.fn(),
}));

vi.mock("vue-router", () => ({ useRouter: () => ({ push: mocks.push }) }));

vi.mock("../api", () => ({
  api: {
    tasksList: mocks.tasksList,
    taskProgress: mocks.taskProgress,
    taskUsage: mocks.taskUsage,
    taskNew: mocks.taskNew,
    taskActive: mocks.taskActive,
    projectsList: mocks.projectsList,
  },
  toUiError: (e: unknown) => e,
}));

import ProtoTasks from "../proto/ProtoTasks.vue";

const stub = { RouterLink: { template: "<a><slot /></a>" } };
const TASK_ID = "01a1e0d0-1376-72ec-8a12-def1d9fad139";

/** Путь: пять пройденных точек, реализация и приёмка впереди. */
function stages(overrides: Record<number, string> = {}) {
  const order = ["STATEMENT", "ANALYSIS", "REVIEW", "APPROVAL", "IMPLEMENTATION", "QA"];
  const label: Record<string, string> = {
    STATEMENT: "постановка",
    ANALYSIS: "анализ",
    REVIEW: "ревью",
    APPROVAL: "подпись",
    IMPLEMENTATION: "реализация",
    QA: "приёмка",
  };
  return order.map((state, i) => ({
    state,
    label: label[state],
    status: overrides[i] ?? (i < 4 ? "passed" : "pending"),
    gate: state === "APPROVAL",
  }));
}

function mountList(progress: any) {
  mocks.tasksList.mockResolvedValue([
    {
      id: TASK_ID,
      display: "Сервер платформы и тонкие клиенты",
      title: "Сервер платформы (devai demon) и клиенты, которые только отображают",
      state: progress.task?.state ?? "IMPLEMENTATION",
      project: "/home/guerrero/.devai",
      created_at: "2026-11-16T18:00:00Z",
      updated_at: "2026-11-16T18:20:00Z",
    },
  ]);
  mocks.projectsList.mockResolvedValue([]);
  mocks.taskUsage.mockResolvedValue(null);
  mocks.taskActive.mockResolvedValue([]);
  mocks.taskProgress.mockResolvedValue(progress);
  return mount(ProtoTasks, { global: { stubs: stub } });
}

describe("ProtoTasks / где мы на пути", () => {
  it("у идущей задачи текущий шаг оранжевый и дышит", async () => {
    const w = mountList({
      task: { state: "IMPLEMENTATION" },
      graph: { stages: stages({ 4: "current" }) },
      running_executions: [{ id: "01a1e700-0000-7000-8000-00000000000c", state: "IMPLEMENTATION", elapsed_seconds: 132 }],
    });
    await flushPromises();
    await flushPromises();

    const now = w.findAll(".p-step.current");
    expect(now).toHaveLength(1);
    expect(now[0].text()).toContain("код");
    expect(now[0].classes()).toContain("busy");
  });

  it("задача стоит на приёмке без прогона — шаг подсвечен, но не дышит", async () => {
    const w = mountList({
      task: { state: "QA" },
      graph: { stages: stages({ 4: "passed", 5: "current" }) },
      running_executions: [],
    });
    await flushPromises();
    await flushPromises();

    const now = w.findAll(".p-step.current");
    expect(now).toHaveLength(1);
    expect(now[0].text()).toContain("приёмка");
    expect(now[0].classes()).not.toContain("busy");
  });

  it("задача вне пути (REWORK) — подсвечена реализация, а не конец пути", async () => {
    // Ядро в REWORK помечает ВСЕ точки пройденными и снимает `current`;
    // список показывал путь целиком зелёным и молчал о том, где работа.
    const w = mountList({
      task: { state: "REWORK" },
      graph: { stages: stages({ 0: "passed", 1: "passed", 2: "passed", 3: "passed", 4: "passed", 5: "passed" }) },
      running_executions: [],
    });
    await flushPromises();
    await flushPromises();

    const now = w.findAll(".p-step.current");
    expect(now).toHaveLength(1);
    expect(now[0].text()).toContain("код");
  });
});
