// Ворктри принадлежит ПРОГОНУ, а не задаче: выбранная засечка меняет диапазон
// коммита (16.11: переключение прогонов не переключало ворктри), и
// незакоммиченный дифф читается так же, как коммит — с подсветкой строк.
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
  taskWorkspaceChanges: vi.fn(),
  taskWorkspaceDiff: vi.fn(),
  taskWorkspaceDiffFull: vi.fn(async () => ({ path: "a.rs", diff: "", binary: null, note: null })),
  workspaceLive: vi.fn(),
  workspaceLiveDiff: vi.fn(),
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

const execA = {
  id: "01a1e4c1-3a13-7192-904d-71a44d93ec25", role_slug: "implementation-agent",
  role_version: 9, status: "COMPLETED", attempt: 1,
  started_at: "2026-11-16T15:00:00Z", finished_at: "2026-11-16T15:30:00Z",
};
const execB = {
  ...execA, id: "01a1e4ea-fd26-75a4-b619-8f62f7d17cac", attempt: 2,
  started_at: "2026-11-16T16:00:00Z", finished_at: "2026-11-16T16:10:00Z",
};

const progress = {
  task, snapshot_at: "", pipeline: { stages },
  graph: {
    stages,
    nodes: [{
      state: "IMPLEMENTATION", kind: "role", role_slug: "implementation-agent", role_version: 9,
      executions: [execA, execB], artifacts: [],
    }],
    edges: [], position: {}, rework: {}, running: [], waits: [], blocking_questions: 0, notes: [],
  },
  allowed_operations: [], running_executions: [], convergence: null,
  attempt_limit: null, agent_failure: null,
};

describe("ворктри следует за прогоном", () => {
  beforeEach(() => {
    mocks.taskProgress.mockResolvedValue(progress);
    mocks.taskWorkspaceChanges.mockImplementation(async (_id: string, execution: string | null) => ({
      task: task.id, state: "IMPLEMENTATION", isolated: true, zero_changes: false,
      partial: false, branch: "rework/x", worktree: "/w", bound_head: "aaaa1111",
      tip: execution === execA.id ? "bbbb2222" : "cccc3333",
      head_before: null, head_after: null, commits: [],
      files: execution === execA.id
        ? [{ status: "M", path: "первый/файл.rs" }]
        : [{ status: "A", path: "второй/файл.rs" }],
      note: null,
    }));
    mocks.workspaceLive.mockResolvedValue({
      task: task.id, worktree: "/w", branch: "rework/x", head: "dddd4444",
      files: [{ path: "живой.rs", status: "M", added: 3, removed: 1 }],
      dirty: 1, truncated: false, running: false, note: null,
    });
    mocks.workspaceLiveDiff.mockResolvedValue({
      path: "живой.rs",
      diff: "--- a/живой.rs\n+++ b/живой.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n keep\n",
      note: null,
    });
  });

  it("переключение засечки перечитывает изменения в рамках её прогона", async () => {
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();

    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();
    // вкладка ворктри — её данные принадлежат прогону, читаются при открытии
    const wtTab = w.findAll(".p-tab").find((b) => b.text().includes("worktree"));
    await wtTab!.trigger("click");
    await flushPromises();

    // по умолчанию выбран последний прогон
    expect(mocks.taskWorkspaceChanges).toHaveBeenCalledWith(task.id, execB.id);
    let files = w.findAll(".p-wtpath").map((f) => f.text());
    expect(files.join(" ")).toContain("второй/файл.rs");

    // переключаемся на первый прогон — ворктри обязан смениться
    const dots = w.findAll(".p-rdhit");
    await dots[0].trigger("click");
    await flushPromises();

    // важно, что диапазон первого прогона ЗАПРОШЕН и показан
    expect(
      mocks.taskWorkspaceChanges.mock.calls.some(
        (c: any[]) => c[0] === task.id && c[1] === execA.id,
      ),
      JSON.stringify(mocks.taskWorkspaceChanges.mock.calls),
    ).toBe(true);
    files = w.findAll(".p-wtpath").map((f) => f.text());
    expect(files.join(" ")).toContain("первый/файл.rs");
    expect(files.join(" ")).not.toContain("второй/файл.rs");
  });

  it("незакоммиченный дифф подсвечивается как коммит, а не голым текстом", async () => {
    const w = mount(ProtoTask, { global: { stubs: { RouterLink: { template: "<a><slot /></a>" } } } });
    await flushPromises();
    await flushPromises();

    const step = w.findAll(".p-vstep")[4];
    if (!step.classes().includes("open")) await step.find(".p-vhead").trigger("click");
    await flushPromises();
    const wtTab = w.findAll(".p-tab").find((b) => b.text().includes("worktree"));
    await wtTab!.trigger("click");
    await flushPromises();
    await flushPromises();

    await w.find(".p-lvfile").trigger("click");
    await flushPromises();
    await flushPromises();

    const lines = w.findAll(".p-diff .p-dl");
    expect(lines.length).toBeGreaterThan(0);
    const classed = lines.map((l) => l.classes().join(" "));
    expect(classed.some((c) => c.includes("add"))).toBe(true);
    expect(classed.some((c) => c.includes("del"))).toBe(true);
  });
});
