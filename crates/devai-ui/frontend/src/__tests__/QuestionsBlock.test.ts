// Вопрос платформы: без ответа человека работа стоит, поэтому кнопки есть в
// карточке, а не только в консоли. Гейт вопроса — из события, не из текста.
import { mount } from "@vue/test-utils";
import { describe, expect, it } from "vitest";

import QuestionsBlock from "../proto/QuestionsBlock.vue";
import type { Question, WorkflowEvent } from "../types";

const q = (over: Partial<Question> = {}): Question => ({
  id: "q1",
  task_id: "t1",
  execution_id: null,
  text: "Ревьюер вернул спеку: продолжаем круг или стоим?",
  context: null,
  options: [],
  blocking: true,
  status: "OPEN",
  answer: null,
  answered_by: null,
  answered_at: null,
  created_at: "2026-11-13T10:00:00Z",
  ...over,
});

const ev = (payload: unknown): WorkflowEvent => ({
  id: "e1", task_id: "t1", kind: "question.raised", actor: "system",
  payload, created_at: "2026-11-13T10:00:00Z",
});

describe("QuestionsBlock", () => {
  it("гейт круга: выбор пунктов и две двери — в анализ или на подпись", async () => {
    const findings = [
      { sev: "blocker", ref: "REQ-1", text: "противоречие в признаке" },
      { sev: "major", ref: "REQ-2", text: "не записано правило" },
      { sev: "blocker", ref: "REQ-3", text: "приёмка не обеспечена" },
    ];
    const w = mount(QuestionsBlock, {
      props: {
        questions: [q({ options: ["вернуть в анализ", "на подпись"], context: "gate=review-cycle blockers=2" })],
        events: [ev({ question_id: "q1", gate: "review-cycle" })],
        findings,
      },
    });

    // Все пункты видны, блокеры отмечены по умолчанию.
    const boxes = w.findAll(".acycle-item input");
    expect(boxes.length).toBe(3);
    expect((boxes[0].element as HTMLInputElement).checked).toBe(true);
    expect((boxes[1].element as HTMLInputElement).checked).toBe(false);
    expect((boxes[2].element as HTMLInputElement).checked).toBe(true);

    const [toAnalysis, toSign] = w.findAll(".a");
    expect(toAnalysis.text()).toContain("вернуть в анализ");
    expect(toSign.text()).toBe("на подпись");

    // Блокеры (1 и 3) отмечены сразу; отмечаем мажорный — в ответ идут 1,2,3.
    await boxes[1].setValue(true);
    await toAnalysis.trigger("click");
    expect(w.emitted("answer")![0][1]).toBe("вернуть в анализ 1,2,3");

    await toSign.trigger("click");
    expect(w.emitted("answer")![1][1]).toBe("на подпись");
  });

  it("гейт круга: три пункта не отмечены — в анализ уйдёт весь список", async () => {
    const w = mount(QuestionsBlock, {
      props: {
        questions: [q({ options: ["вернуть в анализ", "на подпись"] })],
        events: [],
        findings: [{ sev: "minor", ref: "REQ-9", text: "формулировка" }],
      },
    });
    await w.findAll(".a")[0].trigger("click");
    expect(w.emitted("answer")![0][1]).toBe("вернуть в анализ все");
  });

  it("обычный вопрос: свободный ответ, пустой не отправляется", async () => {
    const w = mount(QuestionsBlock, { props: { questions: [q({ text: "Как показывать отказ?" })], events: [] } });
    const btn = w.find(".afree .a");
    expect(btn.attributes("disabled")).toBeDefined();
    await w.find(".afree input").setValue("в строке шага");
    await btn.trigger("click");
    expect(w.emitted("answer")![0][1]).toBe("в строке шага");
  });

  it("протокол раскладывается по пунктам, и ответ даётся на КАЖДЫЙ вопрос", async () => {
    const w = mount(QuestionsBlock, {
      props: {
        questions: [q()],
        events: [],
        protocol: {
          verdict: "QUESTIONS",
          human_paragraph: "не хватает границ и критерия",
          checklist: [
            { item: "user", ok: true, note: null },
            { item: "boundaries", ok: false, note: "не указаны" },
          ],
          questions: ["Где границы задачи?", "Что считается сделанным?"],
        },
      },
    });
    // чек-лист — строки, а не текстом
    expect(w.find(".pverdict").text()).toContain("есть вопросы");
    const rows = w.findAll(".pcheck");
    expect(rows).toHaveLength(2);
    expect(rows[0].text()).toContain("пользователь");
    expect(rows[1].classes()).toContain("bad");

    // по полю на каждый вопрос; пока пусто — отправлять нечего
    const areas = w.findAll(".pq textarea");
    expect(areas).toHaveLength(2);
    expect(w.find(".abtns .a.go").attributes("disabled")).toBeDefined();
    expect(w.text()).toContain("0 из 2 с ответом");

    await areas[0].setValue("границы: только наш дом");
    await areas[1].setValue("сделанным считается запуск без ошибок");
    expect(w.text()).toContain("2 из 2 с ответом");
    await w.find(".abtns .a.go").trigger("click");

    const sent = (w.emitted("answer")![0] as [unknown, string])[1];
    expect(sent).toContain("1) Где границы задачи?");
    expect(sent).toContain("Ответ: границы: только наш дом");
    expect(sent).toContain("2) Что считается сделанным?");
    expect(sent).toContain("Ответ: сделанным считается запуск без ошибок");

    // склеенный текст вопроса не дублируется, когда протокол разложен
    expect(w.find(".atext").exists()).toBe(false);
  });

  it("отвеченные вопросы не висят в блоке", () => {
    const w = mount(QuestionsBlock, {
      props: { questions: [q({ status: "ANSWERED" })], events: [] },
    });
    expect(w.find(".ask").exists()).toBe(false);
  });

  it("гейт по чужому идентификатору не подставляет кнопки возврата", () => {
    const w = mount(QuestionsBlock, {
      props: { questions: [q()], events: [ev({ question_id: "other", gate: "review-return" })] },
    });
    expect(w.findAll(".abtns")).toHaveLength(0);
    expect(w.find(".afree").exists()).toBe(true);
  });

  it("вопрос предела попыток: только два слова платформы, не свободный текст", async () => {
    const w = mount(QuestionsBlock, {
      props: {
        questions: [q({ text: "Предел попыток: role stopped without progress" })],
        events: [
          ev({ question_id: "q1", gate: "attempt-limit" }),
          { ...ev({ question_id: "q1", role: "requirements-analyst", attempt: 6, limit: 5 }),
            kind: "attempt.limit_tripped" },
        ],
        protocol: {
          verdict: "QUESTIONS",
          human_paragraph: "не хватает границ",
          checklist: [],
          questions: ["Где границы?"],
        },
      },
    });
    // полей свободного ответа нет — платформа их отвергнет
    expect(w.findAll(".pq textarea")).toHaveLength(0);
    expect(w.find(".afree").exists()).toBe(false);

    const buttons = w.findAll(".abtns .a");
    expect(buttons.map((b) => b.text())).toEqual(["Продолжить", "Остановить"]);
    expect(w.find(".ahint").text()).toContain("requirements-analyst");
    expect(w.find(".ahint").text()).toContain("6");
    expect(w.find(".ahint").text()).toContain("5");

    await buttons[0].trigger("click");
    expect((w.emitted("answer")![0] as [unknown, string])[1]).toBe("продолжить");
    await buttons[1].trigger("click");
    expect((w.emitted("answer")![1] as [unknown, string])[1]).toBe("остановить");
  });

  it("вопрос гейта не подменяется вопросами постановки", () => {
    // Прецедент 16.11: прогон упал на форме ответа, платформа задала вопрос
    // «чинить источник формы», а карточка показала три вопроса ПОСТАНОВКИ —
    // человек ответил бы не на то.
    const w = mount(QuestionsBlock, {
      props: {
        questions: [
          {
            id: "q-gate", task_id: "t", execution_id: null,
            text: "роль 3 раза подряд не смогла отдать ответ нужной формы — что делать",
            context: "gate=response-form-loop role=implementation-agent attempts=3",
            options: [], blocking: true, status: "OPEN", answer: null,
            answered_by: null, answered_at: null, created_at: "2026-11-16T15:13:18Z",
          } as any,
        ],
        events: [],
        busy: null,
        protocol: {
          verdict: "APPROVED",
          human_paragraph: "постановка принята",
          checklist: [],
          questions: ["консоль входит в объём вехи?", "что с телефоном?", "терминал отдельно?"],
        } as any,
      },
    });
    const text = w.text();
    expect(text).toContain("ответ нужной формы");
    expect(text).not.toContain("консоль входит в объём вехи?");
    // и ответ на него — свободный, а не «ответ на каждый вопрос протокола»
    expect(w.findAll("textarea").length).toBe(0);
    expect(w.findAll("input").length).toBe(1);
  });

  it("вопрос с объявленными вариантами отвечается выбором, а не текстом", () => {
    // Прецедент 16.11 (бюджет): платформа хранит варианты ответа, карточка
    // давала свободное поле — человек писал своё, получал «выбери из
    // сохранённых», а сами варианты были видны только в тексте ошибки.
    const w = mount(QuestionsBlock, {
      props: {
        questions: [
          {
            id: "q-budget", task_id: "t", execution_id: null,
            text: "бюджет задачи исчерпан: 61887057 из 90000000",
            context: "gate=usage-budget role=implementation-agent spent=61887057 limit=90000000",
            options: ["поднять до 151887057", "остановиться"],
            blocking: true, status: "OPEN", answer: null,
            answered_by: null, answered_at: null, created_at: "2026-11-16T16:19:00Z",
          } as any,
        ],
        events: [],
        busy: null,
        protocol: null,
      },
    });
    const buttons = w.findAll("button").map((b) => b.text());
    expect(buttons).toContain("поднять до 151887057");
    expect(buttons).toContain("остановиться");
    // свободного поля нет: ответ ровно из словаря платформы
    expect(w.findAll("input").length).toBe(0);
    expect(w.findAll("textarea").length).toBe(0);
  });
});
