// Поток вместо опроса (REQ-SRV-06): событие сервера двигает стор, `bye`
// помечает разрыв, чужая карточка прогресс не подменяет. EventSource в jsdom
// нет, поэтому тест ставит свой — адрес, события и закрытие проверяются на
// той же функции, что работает в окне и на телефоне.
import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  closeStream,
  openStream,
  resetStreamForTests,
  streamActive,
  streamBreak,
  streamProgress,
  streamState,
  streamTask,
} from "../stream";

class FakeSource {
  static last: FakeSource | null = null;
  url: string;
  closed = false;
  private listeners = new Map<string, ((event: MessageEvent<string>) => void)[]>();

  constructor(url: string) {
    this.url = url;
    FakeSource.last = this;
  }

  addEventListener(kind: string, handler: (event: MessageEvent<string>) => void): void {
    const list = this.listeners.get(kind) ?? [];
    list.push(handler);
    this.listeners.set(kind, list);
  }

  emit(kind: string, data: unknown): void {
    const event = { data: JSON.stringify(data) } as MessageEvent<string>;
    for (const handler of this.listeners.get(kind) ?? []) handler(event);
  }

  close(): void {
    this.closed = true;
  }
}

const progress = (id: string) => ({
  task: { id },
  snapshot_at: "2026-11-16T00:00:00Z",
  pipeline: {},
  graph: null,
});

describe("stream", () => {
  beforeEach(() => {
    resetStreamForTests();
    FakeSource.last = null;
    (globalThis as unknown as { EventSource: unknown }).EventSource = FakeSource;
  });

  it("открывает подписку на задачу и раскладывает снимок по сторам", async () => {
    await openStream("01abc");
    const source = FakeSource.last!;
    expect(source.url).toBe("./events?task=01abc");
    expect(streamTask.value).toBe("01abc");

    source.emit("snapshot", {
      task: "01abc",
      progress: progress("01abc"),
      active: { snapshot_at: "2026-11-16T00:00:01Z", rows: [] },
      error: null,
    });

    expect(streamState.value).toBe("live");
    expect(streamBreak.value).toBeNull();
    expect(streamActive.value?.snapshot_at).toBe("2026-11-16T00:00:01Z");
    expect(streamProgress.value?.task.id).toBe("01abc");
  });

  it("не двигает карточку чужим снимком", async () => {
    await openStream("01abc");
    FakeSource.last!.emit("snapshot", {
      task: "01zzz",
      progress: progress("01zzz"),
      active: null,
      error: null,
    });
    expect(streamProgress.value).toBeNull();
  });

  it("штатная остановка сервера помечает разрыв, а не выдаёт старое за текущее", async () => {
    await openStream(null);
    FakeSource.last!.emit("bye", {
      reason: "сервер штатно остановлен",
      code: "no_server",
    });
    expect(streamState.value).toBe("broken");
    expect(streamBreak.value?.code).toBe("no_server");
    expect(streamBreak.value?.message).toBe("сервер штатно остановлен");
  });

  it("закрытие подписки возвращает стор в покой", async () => {
    await openStream("01abc");
    closeStream();
    expect(streamState.value).toBe("off");
    expect(FakeSource.last?.closed).toBe(true);
  });
});
