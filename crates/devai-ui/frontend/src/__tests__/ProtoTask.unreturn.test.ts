// Тупик «не продолжить и не принять» (16.11): человека вернул отчёт на
// доработку и оказался в REWORK — принять можно только в QA, а отчёт потушен.
// Дверь «вернуть возврат» даёт платформа (`allowed_operations`), окно её только
// показывает: своих правил доступности у окна нет.
import { mount, flushPromises } from "@vue/test-utils";
import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  taskProgress: vi.fn(),
  taskReport: vi.fn(async () => null),
  taskUsage: vi.fn(async () => null),
  evaluationRules: vi.fn(async () => null),
  taskSignature: vi.fn(async () => null),
  artifactsList: vi.fn(async (): Promise<any[]> => []),
  questionsList: vi.fn(async () => []),
  taskEvents: vi.fn(async () => []),
  taskAccept: vi.fn(async () => ({})),
  taskMerge: vi.fn(async () => ({ branch: "rework/x", commit: "abc", text: "merged" })),
  taskDecisions: vi.fn(async (): Promise<any[]> => []),
  taskReturn: vi.fn(async () => ({})),
  taskUnreturn: vi.fn(async () => ({})),
  execTranscript: vi.fn(async () => ({ stdout: "", stderr: "" })),
  artifactContent: vi.fn(async () => ({ shape: "text", artifact_id: "a1", text: "{}" })),
  taskRestate: vi.fn(async () => ({})),
  taskRewind: vi.fn(async () => ({})),
  taskStart: vi.fn(async () => ({})),
  taskRun: vi.fn(async () => ({})),
  execCancel: vi.fn(async () => ({})),
  execGet: vi.fn(async () => null),
}));

vi.mock("vue-router", () => ({
  useRoute: () => ({ params: { id: "01a1e0d0-1376-72ec-8a12-def1d9fad139" } }),
  useRouter: () => ({ push: vi.fn() }),
}));
vi.mock("../api", () => ({ api: mocks, toUiError: (e: any) => ({ message: e?.message ?? String(e) }) }));

import ProtoTask from "../proto/ProtoTask.vue";

const task = {
  id: "01a1e0d0-1376-72ec-8a12-def1d9fad139",
  display: "Сервер платформы и тонкие клиенты",
  title: "Сервер платформы",
  project: "/home/guerrero/.devai",
  state: "REWORK",
  created_at: "2026-11-16T09:00:00Z",
  updated_at: "2026-11-16T11:25:00Z",
};

function progress(allowed: string[]) {
  const order = ["STATEMENT", "ANALYSIS", "REVIEW", "APPROVAL", "IMPLEMENTATION", "QA"];
  return {
    task,
    graph: {
      stages: order.map((state, i) => ({
        state,
        label: state,
        status: "passed",
        gate: state === "APPROVAL" || state === "QA",
      })),
      nodes: order.map((state) => ({
        state,
        kind: "role",
        // у гейта роли нет — только у стадий ролей
        role_slug: state === "APPROVAL" ? null : state.toLowerCase() + "-role",
        role_version: 1,
        executions: [],
        artifacts: [],
      })),
    },
    allowed_operations: allowed,
    running_executions: [],
    quality_gate: null,
  };
}

const stub = { RouterLink: { template: "<a><slot /></a>" } };

describe("ProtoTask / вернуть возврат", () => {
  beforeEach(() => vi.clearAllMocks());

  it("когда платформа разрешает, шаг приёмки показывает дверь и она зовёт операцию", async () => {
    mocks.taskProgress.mockResolvedValue(progress(["unreturn", "run-role-execution(implementation-role)"]));
    const w = mount(ProtoTask, { global: { stubs: stub } });
    await flushPromises();
    await flushPromises();

    const btn = w.findAll(".p-act.unreturn");
    expect(btn).toHaveLength(1);
    await btn[0].trigger("click");
    await flushPromises();
    expect(mocks.taskUnreturn).toHaveBeenCalledWith(task.id, null);
  });

  it("пока платформа двери не даёт, кнопки нет — окно не выдумывает доступность", async () => {
    mocks.taskProgress.mockResolvedValue(progress(["run-role-execution(implementation-role)"]));
    const w = mount(ProtoTask, { global: { stubs: stub } });
    await flushPromises();
    await flushPromises();
    expect(w.findAll(".p-act.unreturn")).toHaveLength(0);
  });
});

describe("ProtoTask / отказ запуска виден", () => {
  beforeEach(() => vi.clearAllMocks());

  it("«отказано» платформы печатается на шаге, а не проглатывается", async () => {
    // Прецедент 16.11: суточный бюджет кончился, `запустить` отвечал
    // «отказано», окно молчало — «кнопка не реагирует».
    mocks.taskProgress.mockResolvedValue(progress(["run-role-execution(implementation-role)"]));
    mocks.taskRun.mockResolvedValue({
      run_id: "r1",
      execution_id: null,
      outcome: "refused",
      reason: "суточный бюджет исчерпан",
      state: "REWORK",
      line: "запуск отклонён: суточный бюджет исчерпан (200000000 из 200000000)",
    });
    const w = mount(ProtoTask, { global: { stubs: stub } });
    await flushPromises();
    await flushPromises();

    // Кнопки живут на раскрытом шаге: открываем реализацию.
    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();

    const run = w.findAll(".p-act.run");
    expect(run.length).toBeGreaterThan(0);
    await run[0].trigger("click");
    await flushPromises();

    const html = w.html();
    expect(html).toContain("суточный бюджет исчерпан");
    // Отказ ПРО ДЕНЬГИ ведёт туда, где деньги меняют.
    expect(html).toContain("поднять бюджет");
  });

  it("отказ не про бюджет не зовёт править цифры", async () => {
    mocks.taskRun.mockResolvedValue({
      outcome: "refused",
      line: "запуск невозможен: state BLOCKED is executed by `none`, not by a role — nothing to launch",
    });
    const w = mount(ProtoTask, { global: { stubs: stub } });
    await flushPromises();

    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();
    const run = w.findAll(".p-act.run");
    expect(run.length).toBeGreaterThan(0);
    await run[0].trigger("click");
    await flushPromises();

    const html = w.html();
    expect(html).toContain("nothing to launch");
    // Прецедент 18.11: ссылка на бюджеты в отказе об остановке уводила человека
    // править цифры вместо того, чтобы снять остановку.
    expect(html).not.toContain("поднять бюджет");
  });
});
