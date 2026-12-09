// Карточка задачи живёт ПОТОКОМ, а не опросом (REQ-SRV-06 AC2/AC5, приёмка «г»):
// пока карточка открыта, сервер сам присылает снимок хода задачи и её рабочего
// дерева, и экран обновляется без выхода из карточки и без запроса «есть ли
// новое». Здесь проверяется именно потребление: открытая подписка, снимок
// прогресса, снимок дерева — и НИ ОДНОГО своего опроса.
import { mount, flushPromises } from "@vue/test-utils";
import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";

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
  execGet: vi.fn(async () => ({ id: "e1", status: "RUNNING", error: null, summary: null })),
  execTranscript: vi.fn(),
  workspaceLive: vi.fn(),
  workspaceLiveDiff: vi.fn(),
  workspaceChanges: vi.fn(async () => null),
  artifactContent: vi.fn(async () => ({ shape: "text", artifact_id: "a1", text: "{}" })),
  taskRestate: vi.fn(async () => ({})),
  taskRewind: vi.fn(async () => ({})),
  taskStart: vi.fn(async () => ({})),
  taskRun: vi.fn(async () => ({})),
  taskResume: vi.fn(async () => ({})),
  execCancel: vi.fn(async () => ({})),
}));

vi.mock("../api", () => ({
  isRpcTransport: () => false, api: mocks, toUiError: (e: any) => ({ message: e?.message ?? String(e) }) }));
vi.mock("../stream", async () => {
  const { ref } = await import("vue");
  return {
    openStream: vi.fn(async () => {}),
    closeStream: vi.fn(),
    streamProgress: ref(null),
    streamWorkspace: ref(null),
  };
});
vi.mock("vue-router", () => ({
  useRoute: () => ({ params: { id: "01a1b851-0000-7000-8000-000000000001" } }),
  useRouter: () => ({ push: vi.fn() }),
}));

import ProtoTask from "../proto/ProtoTask.vue";
import { openStream, streamProgress, streamWorkspace } from "../stream";

const task = {
  id: "01a1b851-0000-7000-8000-000000000001", project_id: null,
  title: "Контроль токенов", business_description: "Постановка.", human_name: null,
  state: "IMPLEMENTATION", return_state: null, requirements_seq: 1, lock_version: 9,
  created_at: "2026-11-15T10:00:00Z", updated_at: "2026-11-15T10:00:00Z", display: "Контроль токенов",
};

const stages = [
  ["STATEMENT", "постановка", "done"], ["ANALYSIS", "анализ", "done"],
  ["REVIEW", "ревью", "done"], ["APPROVAL", "подпись", "done"],
  ["IMPLEMENTATION", "реализация", "current"], ["QA", "приёмка", "todo"],
].map(([state, label, status]) => ({ state, label, status, gate: false, status_word: "" }));

const exec = {
  id: "e1", role_slug: "implementation-agent", role_version: 1, status: "RUNNING",
  started_at: "2026-11-15T22:11:00Z", finished_at: null,
};

function progressAt(state: string, updated: string, title: string) {
  return {
    task: { ...task, state, updated_at: updated, title },
    snapshot_at: "", pipeline: { stages },
    graph: {
      stages,
      nodes: [{ state, kind: "role", role_slug: "implementation-agent", role_version: 1, executions: [exec], artifacts: [] }],
      edges: [], position: {}, rework: {}, running: ["e1"], waits: [], blocking_questions: 0, notes: [],
    },
    allowed_operations: [], running_executions: [], convergence: null, attempt_limit: null, agent_failure: null,
  };
}

function workspace() {
  return {
    task: task.id, worktree: "/tmp/wt", branch: "rework/x", head: "abcdef1234567890",
    files: [{ path: "crates/from_stream.rs", status: "M", added: 7, removed: 1 }],
    dirty: 1, truncated: false, running: true, note: null,
  };
}

describe("карточка потребляет поток сервера", () => {
  beforeEach(() => {
    (streamProgress as any).value = null;
    (streamWorkspace as any).value = null;
    mocks.taskProgress.mockResolvedValue(progressAt("IMPLEMENTATION", task.updated_at, task.title));
  });
  afterEach(() => vi.clearAllMocks());

  it("открывает подписку на свою задачу и закрывает её при уходе", async () => {
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    expect(openStream).toHaveBeenCalledWith(task.id);
    w.unmount();
    // Возврат в список снова подписывает приложение БЕЗ задачи: список
    // продолжает видеть идущие работы (одна подписка на всё приложение).
    expect(openStream).toHaveBeenLastCalledWith(null);
  });

  it("снимок потока обновляет карточку и дерево без своего опроса", async () => {
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    const readsAfterMount = mocks.taskProgress.mock.calls.length;

    // Сервер присылает снимок: задача перешла в QA и обновилась.
    (streamProgress as any).value = progressAt("IMPLEMENTATION", "2026-11-15T23:30:00Z", "Обновлено потоком");
    (streamWorkspace as any).value = workspace();
    await flushPromises();
    await flushPromises();

    // Панели перечитаны по факту изменения (это операции, не таймер).
    expect(mocks.taskProgress.mock.calls.length).toBeGreaterThan(readsAfterMount);
    expect(mocks.taskProgress).toHaveBeenLastCalledWith(task.id);

    // Дерево нарисовано ИЗ СНИМКА: своего чтения `workspaceLive` не было.
    expect(mocks.workspaceLive).not.toHaveBeenCalled();
    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();
    await w.findAll(".p-tab").find((t) => t.text() === "worktree")!.trigger("click");
    await flushPromises();
    expect(w.find(".p-live").text()).toContain("crates/from_stream.rs");
  });

  it("одинаковый снимок не перечитывает панели", async () => {
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    const reads = mocks.taskProgress.mock.calls.length;
    // Тот же updated_at/state — сервер прислал снимок без изменений.
    (streamProgress as any).value = progressAt("IMPLEMENTATION", task.updated_at, task.title);
    await flushPromises();
    expect(mocks.taskProgress.mock.calls.length).toBe(reads);
  });
});
