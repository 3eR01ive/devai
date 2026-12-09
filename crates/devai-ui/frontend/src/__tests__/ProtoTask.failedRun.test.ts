// Задача, у которой прогон упал, обязана это ПОКАЗАТЬ: платформа записала
// причину (exec.get: класс и текст отказа; progress.agent_failure: словами о
// провале агента), окно раньше писало «этот прогон ничего не отдал» — правда
// без причины и без пути дальше.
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
  taskEvents: vi.fn(async () => []),
  taskDecisions: vi.fn(async (): Promise<any[]> => []),
  execGet: vi.fn(),
  execTranscript: vi.fn(),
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
  execContinue: vi.fn(async () => ({ line: "started" })),
}));

vi.mock("vue-router", () => ({
  useRoute: () => ({ params: { id: "01a1b851-0000-7000-8000-000000000001" } }),
  useRouter: () => ({ push: vi.fn() }),
}));
vi.mock("../api", () => ({
  isRpcTransport: () => false, api: mocks, toUiError: (e: any) => ({ message: e?.message ?? String(e) }) }));

import ProtoTask from "../proto/ProtoTask.vue";

const task = {
  id: "01a1b851-0000-7000-8000-000000000001", project_id: null,
  title: "Контроль токенов", business_description: "Постановка.", human_name: null,
  state: "BLOCKED", return_state: null, requirements_seq: 1, lock_version: 9,
  created_at: "2026-11-15T10:00:00Z", updated_at: "2026-11-15T10:00:00Z", display: "Контроль токенов",
};

const stages = [
  ["STATEMENT", "постановка", "done"], ["ANALYSIS", "анализ", "done"],
  ["REVIEW", "ревью", "done"], ["APPROVAL", "подпись", "done"],
  ["IMPLEMENTATION", "реализация", "current"], ["QA", "приёмка", "todo"],
].map(([state, label, status]) => ({ state, label, status, gate: false, status_word: "" }));

const failedExec = {
  id: "01a1e06d-130f-7522-8168-b6456445f81d", role_slug: "implementation-agent",
  role_version: 1, status: "FAILED", attempt: 1,
  started_at: "2026-11-15T18:16:47Z", finished_at: "2026-11-15T18:32:18Z",
};

const progress = {
  task, snapshot_at: "", pipeline: { stages },
  graph: {
    stages,
    nodes: [{ state: "IMPLEMENTATION", kind: "role", role_slug: "implementation-agent", role_version: 1, executions: [failedExec], artifacts: [] }],
    edges: [], position: {}, rework: {}, running: [], waits: [], blocking_questions: 0, notes: [],
  },
  allowed_operations: [], running_executions: [], convergence: null,
  attempt_limit: { role: "implementation-agent", attempts: 0, limit: 5, line: "попыток без прогресса: 0 из 5" },
  agent_failure: {
    agent: "hermes", class: "provider_rate", class_word: "провайдер ограничил темп или квоту",
    action: "снизить темп или повторить позже", series_count: 1, threshold: 3, window_count: 1,
    total_failures: 10, first_at: "2026-11-15T18:32:18Z", last_at: "2026-11-15T18:32:18Z",
    parked: false, exit_code: 2, duration_ms: 931277, tail: "…(усечено) run out of iteration budget",
  },
};

const row = {
  id: failedExec.id, task_id: task.id, role_slug: "implementation-agent", role_version: 1,
  status: "FAILED", summary: null, failure_class: "provider", attempt: 1,
  error: "`hermes` exited with exit status: 2\nstderr: (empty)\nstdout:\nI've run out of iteration budget mid-implementation.",
  started_at: failedExec.started_at, finished_at: failedExec.finished_at,
};

describe("упавший прогон виден", () => {
  beforeEach(() => {
    mocks.taskProgress.mockResolvedValue(progress);
    mocks.execGet.mockResolvedValue(row);
    mocks.execTranscript.mockResolvedValue({
      execution: failedExec.id, task: task.id, role: "implementation-agent", status: "FAILED",
      running: false, started_at: row.started_at, finished_at: row.finished_at,
      stdout: "I've run out of iteration budget", stderr: "", stdout_bytes: 30, stderr_bytes: 0,
      truncated: false, note: null,
    });
  });

  it("отказ — вкладка ВНУТРИ шага, без баннера поверх карточки", async () => {
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();

    // задачи-wide баннера нет: провал принадлежит шагу
    expect(w.find(".p-alert").exists()).toBe(false);

    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();
    await flushPromises();

    // на самом шаге видно, что он упал
    expect(w.findAll(".p-failchip").length).toBeGreaterThan(0);
    const tabs = w.findAll(".p-tab").map((t) => t.text());
    expect(tabs[0]).toBe("отказ");
    expect(tabs).toContain("консоль");

    // и во вкладке — причина словами платформы
    const fail = w.find(".rf-t");
    expect(fail.exists()).toBe(true);
    expect(fail.text()).toContain("out of iteration budget");
    expect(w.find(".rf-h").text()).toContain("провайдер");
  });

  it("мемо прогона не врёт «ничего не отдал», когда прогон упал", async () => {
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();
    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();
    await flushPromises();

    const memo = w.find(".p-runmemo");
    expect(memo.text()).toContain("прогон упал");
    expect(memo.text()).not.toContain("ничего не отдал");
  });

  it("строка отказа пуста, но поток есть — показываем поток, а не «только статус»", async () => {
    mocks.execGet.mockResolvedValue({ ...row, error: null });
    mocks.execTranscript.mockResolvedValue({
      execution: failedExec.id, task: task.id, role: "implementation-agent", status: "FAILED",
      running: false, started_at: row.started_at, finished_at: row.finished_at,
      stdout: "I've run out of iteration budget mid-implementation", stderr: "",
      stdout_bytes: 49, stderr_bytes: 0, truncated: false, note: null,
    });
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();
    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();
    await flushPromises();

    expect(w.find(".rf-note").text()).toContain("поток прогона");
    expect(w.find(".rf-t").text()).toContain("out of iteration budget");
  });

  it("остановленный прогон метится как «остановлен», а не «упал»", async () => {
    mocks.taskProgress.mockResolvedValue({
      ...progress,
      graph: { ...progress.graph, nodes: [{ ...progress.graph.nodes[0], executions: [{ ...failedExec, status: "CANCELLED" }] }] },
    });
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();
    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();
    await flushPromises();
    expect(w.find(".p-failchip").text()).toBe("остановлен");
  });

  it("у упавшего прогона есть «продолжить»: тот же разговор, а не новый заход", async () => {
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();

    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();
    await flushPromises();

    const cont = w.find(".p-act.cont");
    expect(cont.exists()).toBe(true);
    expect(cont.text()).toContain("продолжить");
    // «продолжить» и «запустить» — разные действия: на упавшем шаге нет
    // кнопки нового захода, есть только дверь в тот же разговор.
    // «запустить» (новый заход) на упавшем шаге нет — только дверь в тот же разговор
    expect(step.text()).not.toContain("запустить");

    await cont.trigger("click");
    await flushPromises();
    expect(mocks.execContinue).toHaveBeenCalledWith(failedExec.id);
  });

  it("стоящее дело помечает СВОЮ стадию, а не все подряд", async () => {
    // Прецедент: задача в BLOCKED, все пройденные узлы зелёные — и не видно,
    // где именно она стоит. Метка «сейчас» должна стоять на стадии возврата.
    mocks.taskProgress.mockResolvedValue({
      ...progress,
      task: { ...task, state: "BLOCKED", return_state: "IMPLEMENTATION" },
    });
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();

    const marked = w.findAll(".p-vstep.now");
    expect(marked).toHaveLength(1);
    expect(marked[0].text()).toContain("реализация");
    expect(marked[0].find(".p-nowchip").text()).toBe("стоит здесь");
  });

  it("вкладка «отказ» показывает строку СВОЕГО прогона, а не чужого шага", async () => {
    // Прецедент 16.11: в отказе реализации был виден вердикт аудитора
    // («RETURN (evaluation FAIL…)») — строка прогона хранилась одна на карточку.
    const implExec = { ...failedExec, role_slug: "implementation-agent" };
    const qaExec = {
      id: "01a1e500-0000-7000-8000-00000000000a", role_slug: "quality-auditor",
      role_version: 18, status: "COMPLETED", attempt: 1,
      started_at: "2026-11-16T17:00:00Z", finished_at: "2026-11-16T17:10:00Z",
    };
    mocks.taskProgress.mockResolvedValue({
      ...progress,
      graph: {
        ...progress.graph,
        nodes: [
          { ...progress.graph.nodes[0], executions: [implExec] },
          { state: "QA", kind: "role", role_slug: "quality-auditor", role_version: 18,
            executions: [qaExec], artifacts: [] },
        ],
      },
    });
    mocks.execGet.mockImplementation(async (execId: string) =>
      execId === implExec.id
        ? {
            ...row,
            role_slug: "implementation-agent",
            error: "$.requirement_coverage[0]: expected object, got string",
          }
        : {
            id: qaExec.id, task_id: task.id, role_slug: "quality-auditor", role_version: 18,
            status: "COMPLETED", summary: null, failure_class: null, attempt: 1,
            error: null, started_at: qaExec.started_at, finished_at: qaExec.finished_at,
          });

    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();

    // открываем ОБА шага, чтобы строки обоих прогонов успели прочитаться
    const steps = w.findAll(".p-vstep");
    for (const idx of [4, 5]) {
      const st = steps[idx];
      if (!st.classes().includes("open")) await st.find(".p-vhead").trigger("click");
      await flushPromises();
    }
    const st = w.findAll(".p-vstep")[4];
    if (!st.classes().includes("open")) await st.find(".p-vhead").trigger("click");
    await flushPromises();

    const failTab = w.findAll(".p-tab").find((b) => b.text() === "отказ");
    if (failTab) await failTab.trigger("click");
    await flushPromises();

    const rf = w.find(".rf-t");
    expect(rf.exists()).toBe(true);
    expect(rf.text()).toContain("requirement_coverage");
    expect(rf.text()).not.toContain("RETURN");
    expect(w.find(".rf-h b").text()).toBe("implementation-agent");
  });
});
