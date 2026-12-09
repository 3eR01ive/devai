// Экран вливания (task 01a1a40a, REQ-MM-08): очередь, подготовленный набор,
// человеческое пояснение по каждому столкновению и ОДНА кнопка «влить»,
// недоступная без причины. Сеть/IPC не участвует: api замокан.
import { flushPromises, mount } from "@vue/test-utils";
import { beforeEach, describe, expect, it, vi } from "vitest";
import MergeView from "../views/MergeView.vue";
import { applyGate, queueLine, totalsLine } from "../merge_view";
import type { MergePreviewView, MergeQueueView } from "../types";

const mocks = vi.hoisted(() => ({
  mergeQueue: vi.fn(),
  mergePrepare: vi.fn(),
  mergeShow: vi.fn(),
  mergeSign: vi.fn(),
  mergeApply: vi.fn(),
  mergeAnswer: vi.fn(),
}));

vi.mock("../api", () => ({
  api: {
    mergeQueue: mocks.mergeQueue,
    mergePrepare: mocks.mergePrepare,
    mergeShow: mocks.mergeShow,
    mergeSign: mocks.mergeSign,
    mergeApply: mocks.mergeApply,
    mergeAnswer: mocks.mergeAnswer,
  },
  toUiError: (e: unknown) => e,
}));

const stubs = { RouterLink: { template: "<a><slot /></a>" } };

function queue(): MergeQueueView {
  return {
    repo: "/tmp/repo",
    base_ref: "master",
    base_head: "0123456789abcdef",
    rows: [
      {
        task_id: "t1",
        name: "Основа",
        branch: "rework/t1",
        start_point: "0123456789abcdef",
        status: "READY",
        status_word: "готовится",
        wait_on: [],
        reason: null,
      },
      {
        task_id: "t2",
        name: "Смысл",
        branch: "rework/t2",
        start_point: null,
        status: "STOPPED",
        status_word: "остановлено",
        wait_on: [],
        reason: "столкновение в docs/message.txt",
      },
    ],
    unavailable: [
      {
        task_id: "t3",
        name: "Без ветки",
        branch: "rework/t3",
        start_point: null,
        status: "STOPPED",
        status_word: "остановлено",
        wait_on: [],
        reason: "ветка не найдена — вливать нечего",
      },
    ],
    cycle: null,
    note: "порядок выведен из зависимостей",
  };
}

function preview(overrides: Partial<MergePreviewView> = {}): MergePreviewView {
  const run = {
    id: "run-1",
    repo: "/tmp/repo",
    base_ref: "master",
    base_head: "0123456789abcdef",
    preview_branch: "merge/preview/run-1",
    preview_dir: "/tmp/home/merge-runs/run-1",
    status: "PREPARED",
    checks: [
      { name: "проверки", command: "sh verify.sh", ok: true, exit_code: 0, tail: "" },
    ],
    report: {},
    signature_actor: null,
    signature_rationale: null,
    signed_base_head: null,
    signed_preview_head: null,
    signed_cases: [],
    created_at: "2026-11-17T10:00:00Z",
    prepared_at: "2026-11-17T10:00:01Z",
    signed_at: null,
    applied_at: null,
  };
  return {
    run,
    run_status_word: "подготовлено",
    sign_block: null,
    base_ref: "master",
    base_head: "0123456789abcdef",
    preview_head: "fedcba9876543210",
    preview_head_error: null,
    preview_dir: "/tmp/home/merge-runs/run-1",
    items: [
      {
        task_id: "t1",
        name: "Ранг",
        branch: "rework/t1",
        status: "PREPARED",
        status_word: "подготовлено",
        class_word: "механическое",
        class: "mechanical",
        template: "renumber-step",
        explanation:
          "Ветка «Ранг» добавила миграцию с номером, который в подготовленном наборе уже занят другой веткой. Номер сдвинут на свободный.",
        diagnosis: {},
        probed_against: "0123456789abcdef",
        files: [
          {
            path: "migrations/manifest.json",
            status: "M",
            diff: "+  \"id\": \"004_b\"",
            diff_error: null,
          },
        ],
        commit: "aaaa1111",
        question: null,
      },
      {
        task_id: "t2",
        name: "Смысл",
        branch: "rework/t2",
        status: "STOPPED",
        status_word: "остановлено",
        class_word: "смысловое",
        class: "semantic",
        template: null,
        explanation: "Ветка «Смысл» меняет те же места — выбор остаётся за человеком.",
        diagnosis: { reason: "ни один шаблон не покрывает" },
        probed_against: "0123456789abcdef",
        files: [],
        commit: null,
        question: {
          id: "q1",
          run_id: "run-1",
          task_id: "t2",
          text: "Ветка «Смысл» меняет те же места. Что оставляем?",
          context: null,
          options: ["оставить прочтение подготовленного набора", "оставить прочтение ветки"],
          status: "OPEN",
          answer: null,
          answered_by: null,
          answered_at: null,
          created_at: "2026-11-17T10:00:02Z",
        },
      },
    ],
    unavailable: [],
    waiting: [],
    questions: [],
    checks: run.checks,
    button: {
      label: "влить: 1 ветк(и) в основную ветку «master»",
      available: false,
      reason: "проверки зелёные; сначала подпишите набор",
    },
    totals: { prepared: 1, merged: 0, stopped: 1, waiting: 0, unavailable: 0, total: 2 },
    report: {},
    note: "рабочее дерево подготовленного набора: /tmp/home/merge-runs/run-1",
    ...overrides,
  };
}

beforeEach(() => {
  Object.values(mocks).forEach((mock) => mock.mockReset());
  mocks.mergeQueue.mockResolvedValue(queue());
  mocks.mergePrepare.mockResolvedValue({
    run: preview().run,
    run_status_word: "подготовлено",
    sign_block: null,
    items: [],
    questions: [],
    unavailable: [],
    button: preview().button,
    totals: preview().totals,
    reused: false,
    note: "подготовлено 1, остановлено 1, ждёт 0",
  });
  mocks.mergeShow.mockResolvedValue(preview());
});

async function mountWithQueue() {
  const wrapper = mount(MergeView, { global: { stubs } });
  await wrapper.find("input.mono").setValue("/tmp/repo");
  const queueButton = wrapper
    .findAll("button")
    .find((button) => button.text().includes("Очередь"));
  await queueButton!.trigger("click");
  await flushPromises();
  return wrapper;
}

describe("MergeView", () => {
  it("shows the queue, the branchless task and the prepared explanation", async () => {
    const w = await mountWithQueue();
    expect(w.text()).toContain("вне очереди");
    expect(w.text()).toContain("Основа — rework/t1");
    expect(w.text()).toContain("ветка не найдена");
    w.unmount();
  });

  it("explains every case in plain words and offers the declared readings", async () => {
    const w = await mountWithQueue();
    const prepareButton = w
      .findAll("button")
      .find((button) => button.text().includes("Подготовить"));
    await prepareButton!.trigger("click");
    await flushPromises();
    expect(w.text()).toContain("Ветка «Ранг» добавила миграцию");
    expect(w.text()).toContain("шаблон «renumber-step»");
    expect(w.text()).toContain("показать дифф");
    expect(w.text()).toContain("Что оставляем");
    const options = w.findAll('input[type="radio"]').map((i) => (i.element as HTMLInputElement).value);
    expect(options).toEqual([
      "оставить прочтение подготовленного набора",
      "оставить прочтение ветки",
    ]);
    w.unmount();
  });

  it("keeps the merge button disabled until the operator writes a reason", async () => {
    const w = await mountWithQueue();
    const prepareButton = w
      .findAll("button")
      .find((button) => button.text().includes("Подготовить"));
    await prepareButton!.trigger("click");
    await flushPromises();
    const hold = w.find("button.hold");
    expect(hold.attributes("disabled")).toBeDefined();
    await w.find(".merge-action input").setValue("разбор прочитан");
    await flushPromises();
    expect(w.find("button.hold").attributes("disabled")).toBeUndefined();
    w.unmount();
  });

  it("names a semantic stop in the explanation and never claims the decision", async () => {
    const w = await mountWithQueue();
    const prepareButton = w
      .findAll("button")
      .find((button) => button.text().includes("Подготовить"));
    await prepareButton!.trigger("click");
    await flushPromises();
    expect(w.text()).toContain("остановлено");
    expect(w.text()).toContain("выбор остаётся за человеком");
    w.unmount();
  });
});

describe("merge_view rules", () => {
  it("prints the words the server sent instead of keeping its own dictionary", () => {
    // Токен, которого окно не знает: слово приходит с сервера и печатается
    // как есть — своей копии словаря у окна больше нет (mt/dry).
    const row = {
      ...queue().rows[0],
      status: "FUTURE_TOKEN",
      status_word: "слово сервера",
    };
    expect(queueLine(row)).toContain("слово сервера · от 01234567");
  });

  it("summarises the run on one line", () => {
    expect(totalsLine(preview())).toBe("влито 0 · подготовлено 1 · остановлено 1 · ждёт 0");
  });

  it("keeps the hold closed on the server's own sign_block and allows it with a reason", () => {
    const red = preview();
    red.sign_block = "не зелёные проверки: тесты";
    expect(applyGate(red, "причина").enabled).toBe(false);
    expect(applyGate(red, "причина").why).toBe("не зелёные проверки: тесты");
    expect(applyGate(preview(), "").enabled).toBe(false);
    expect(applyGate(preview(), "прочитал").enabled).toBe(true);
    // Подписанный набор вливается: запрет второй подписи не закрывает кнопку.
    const signed = preview();
    signed.run.status = "SIGNED";
    signed.sign_block = "набор уже подписан — подпись не выдаётся второй раз";
    expect(applyGate(signed, "прочитал").enabled).toBe(true);
  });

  it("renders a queue row without inventing a start point", () => {
    expect(queueLine(queue().rows[0])).toContain("готовится · от 01234567");
    expect(queueLine(queue().rows[1])).toContain("остановлено · от —");
  });
});
