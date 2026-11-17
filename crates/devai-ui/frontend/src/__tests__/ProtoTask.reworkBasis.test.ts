// Основание работы: человек возвращает задачу с приёмки и пишет свои слова —
// карточка обязана показать, ПОЧЕМУ шаг идёт сейчас. Без этого реализация
// выглядит запущенной «просто так» (прецедент 16.11).
import { mount, flushPromises } from "@vue/test-utils";
import { describe, expect, it, vi, beforeEach } from "vitest";

const mocks = vi.hoisted(() => ({
  taskProgress: vi.fn(),
  taskReport: vi.fn(async () => null),
  taskUsage: vi.fn(async () => null),
  evaluationRules: vi.fn(async () => null),
  taskSignature: vi.fn(async () => null),
  artifactsList: vi.fn(async (): Promise<any[]> => []),
  questionsList: vi.fn(async () => []),
  taskEvents: vi.fn(async (): Promise<any[]> => []),
  taskDecisions: vi.fn(async (): Promise<any[]> => []),
  execGet: vi.fn(async () => null),
  execTranscript: vi.fn(async () => null),
  artifactContent: vi.fn(async () => ({ shape: "text", artifact_id: "a1", text: "{}" })),
  taskRestate: vi.fn(async () => ({})),
  taskRewind: vi.fn(async () => ({})),
  taskStart: vi.fn(async () => ({})),
  taskRun: vi.fn(async () => ({})),
  taskResume: vi.fn(async () => ({})),
  taskAccept: vi.fn(async () => ({})),
  taskReturn: vi.fn(async () => ({})),
  taskMerge: vi.fn(async () => ({ branch: "", commit: "", text: "" })),
  execCancel: vi.fn(async () => ({})),
  execContinue: vi.fn(async () => ({ line: "" })),
}));

vi.mock("vue-router", () => ({
  useRoute: () => ({ params: { id: "01a1e0d0-1376-72ec-8a12-def1d9fad139" } }),
  useRouter: () => ({ push: vi.fn() }),
}));
vi.mock("../api", () => ({ api: mocks, toUiError: (e: any) => ({ message: e?.message ?? String(e) }) }));

import ProtoTask from "../proto/ProtoTask.vue";

const task = {
  id: "01a1e0d0-1376-72ec-8a12-def1d9fad139", project_id: null,
  title: "Сервер платформы", business_description: "Постановка.", human_name: null,
  state: "IMPLEMENTATION", return_state: null, requirements_seq: 1, lock_version: 5,
  created_at: "2026-11-16T10:00:00Z", updated_at: "2026-11-16T16:00:00Z",
  display: "Сервер платформы",
};

const stages = [
  ["STATEMENT", "постановка", "done"], ["ANALYSIS", "анализ", "done"],
  ["REVIEW", "ревью", "done"], ["APPROVAL", "подпись", "done"],
  ["IMPLEMENTATION", "реализация", "current"], ["QA", "приёмка", "todo"],
].map(([state, label, status]) => ({ state, label, status, gate: false, status_word: "" }));

const progress = {
  task, snapshot_at: "", pipeline: { stages },
  graph: {
    stages,
    nodes: [{
      state: "IMPLEMENTATION", kind: "role", role_slug: "implementation-agent", role_version: 9,
      executions: [{
        id: "01a1e4c1-3a13-7192-904d-71a44d93ec25", role_slug: "implementation-agent",
        role_version: 9, status: "RUNNING", attempt: 1,
        started_at: "2026-11-16T16:20:00Z", finished_at: null,
      }],
      artifacts: [],
    }],
    edges: [], position: {}, rework: {}, running: [], waits: [], blocking_questions: 0, notes: [],
  },
  allowed_operations: [], running_executions: [], convergence: null,
  attempt_limit: null, agent_failure: null,
};

const returnDecision = {
  id: "d-return", task_id: task.id, kind: "quality_return", verdict: "REJECTED",
  actor: "guerrero", created_at: "2026-11-16T16:12:00Z",
  rationale: "Пункты 3 и 5 не закрыты: консоль осталась растущим файлом, телефон не проверен. Плюс сервер должен отказывать вторым экземпляром — этого нет.",
  refs: ["rep-1"], payload: {},
};

describe("основание работы видно", () => {
  beforeEach(() => {
    mocks.taskProgress.mockResolvedValue(progress);
    // Возврат — событие истории, не строка решений.
    mocks.taskEvents.mockResolvedValue([{
      seq: 12, kind: "quality.returned", actor: "guerrero",
      created_at: "2026-11-16T16:12:00Z",
      payload: {
        rationale:
          "Пункты 3 и 5 не закрыты: консоль осталась растущим файлом, телефон не проверен.",
      },
    }]);
  });

  it("шаг, который идёт сейчас, показывает возврат и слова человека", async () => {
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();

    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();

    const basis = w.find(".p-basis");
    expect(basis.exists()).toBe(true);
    expect(basis.text()).toContain("возврат с приёмки");
    expect(basis.text()).toContain("guerrero");
    // слова человека — дословно, а не пересказ
    expect(basis.text()).toContain("консоль осталась растущим файлом");
  });

  it("без возврата блока нет — карточка не выдумывает основание", async () => {
    mocks.taskEvents.mockResolvedValue([]);
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();
    expect(w.find(".p-basis").exists()).toBe(false);
  });

  it("дело стоит вне пути (BLOCKED/REWORK) — текущий шаг всё равно оранжевый", async () => {
    // Прецедент 16.11: задача в BLOCKED с возвратом в REWORK, а REWORK — не
    // стадия пути, поэтому «сейчас» не совпадало ни с одним шагом и ничего не
    // подсвечивалось: «нихуя по пути не ясно, где мы».
    mocks.taskProgress.mockResolvedValue({
      ...progress,
      task: { ...task, state: "BLOCKED", return_state: "REWORK" },
    });
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();

    const marked = w.findAll(".p-vstep.now");
    expect(marked).toHaveLength(1);
    expect(marked[0].text()).toContain("реализация");
  });

  it("пока идёт работа, узел «сейчас» помечен как занятый (лоадер)", async () => {
    mocks.taskProgress.mockResolvedValue({
      ...progress,
      running_executions: [{ id: "01a1e4c1-3a13-7192-904d-71a44d93ec25", state: "IMPLEMENTATION" }],
      graph: {
        ...progress.graph,
        nodes: [{
          ...progress.graph.nodes[0],
          executions: [{ ...progress.graph.nodes[0].executions[0], status: "RUNNING" }],
        }],
      },
    });
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();
    const busy = w.findAll(".p-vstep.now.busy");
    expect(busy).toHaveLength(1);
    expect(busy[0].text()).toContain("реализация");
  });

  it("основание не показывается на самой приёмке — возврат объясняет работу, а не проверку", async () => {
    // Прецедент 16.11: у шага «приёмка» в основании стоял «возврат с приёмки» —
    // то есть приёмка объясняла сама себя.
    mocks.taskProgress.mockResolvedValue({
      ...progress,
      task: { ...task, state: "QA" },
      graph: {
        ...progress.graph,
        nodes: [
          { ...progress.graph.nodes[0], executions: [], artifacts: [] },
          { state: "QA", kind: "role", role_slug: "quality-auditor", role_version: 18,
            executions: [{
              id: "01a1e600-0000-7000-8000-00000000000b", role_slug: "quality-auditor",
              role_version: 18, status: "RUNNING", attempt: 1,
              started_at: "2026-11-16T18:20:00Z", finished_at: null,
            }], artifacts: [] },
        ],
      },
    });
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();

    const qa = w.findAll(".p-vstep")[5];
    if (!qa.classes().includes("open")) await qa.find(".p-vhead").trigger("click");
    await flushPromises();
    expect(w.find(".p-basis").exists()).toBe(false);
  });
});
