// Единственная дверь фронта в данные — ОПЕРАЦИЯ ПО ИМЕНИ.
//
// Клиент не держит ни перечня команд, ни таблицы «команда → операция», ни
// списка разрешённых мутаций (REQ-SRV-05 AC3/AC4): он называет опубликованную
// операцию и передаёт её объявленные аргументы, а класс (чтение/мутация) и
// право записи проверяет СЕРВЕР (REQ-SRV-04). Каждая функция ниже называет
// операцию на месте вызова, поэтому новая операция сервера становится доступна
// без выпуска нового окна — в пределах того, что окно умеет рисовать.
//
// Два транспорта, ОДНА дверь (task 01a1be98, REQ-LAN-05): в окне вызов идёт
// через Tauri-команду `platform_call`, на телефоне — POST /rpc того же
// процесса, который ПЕРЕСЫЛАЕТ `{op, args}` серверу. Отдельного набора прав и
// отдельной реализации чтения/записи у телефона нет.
//
// Машинные команды (`session_info`, `stream_url`, `homes_activate`, `lan_*`,
// `inbox_view`, `artifact_content`) остаются своими: это факты этой машины и
// этого процесса, а не данные платформы (REQ-SRV-05 AC4). Влитие — НЕ такая
// команда: это доменный акт, его выполняет сервер (`task.merge`).
import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import type {
  LiveDiffView,
  LiveWorktreeView,
  ExecRow,
  ExecTranscriptView,
  MergeOutcome,
  RulebookView,
  TaskUsageView,
  UsageOverviewView,
  UsageSummaryView,
  SourceSliceView,
  ActiveSnapshot,
  AgentStatusView,
  ArtifactContent,
  ArtifactView,
  BudgetLimits,
  BundleFormInput,
  BundleHandleView,
  BundleMutationView,
  Decision,
  DependenciesView,
  ExecutionView,
  HomeRecord,
  HomeRecordsView,
  LanStatus,
  LivenessView,
  ModelSnapshot,
  OpDescriptor,
  RpcRequest,
  RpcResponse,
  ProbeView,
  ProgressView,
  Project,
  Question,
  QualityReportView,
  RunStartOutcome,
  SessionInfo,
  SignatureView,
  StatusView,
  SwitchResultView,
  Task,
  MergePreviewView,
  MergePrepareView,
  MergeQueueView,
  TaskCreated,
  UiError,
  WaitSnapshot,
  WorkflowEvent,
  WorkspaceChangesView,
  WorkspaceDiffView,
} from "./types";

// Внутри Tauri webview есть мост; в браузере телефона его нет, и дверью
// становится HTTP-поверхность того же окна. Всё остальное (окно, а также
// node-харнесс фронтовых тестов, где нет ни window, ни document) идёт через
// IPC-транспорт: браузер — это именно страница с document и fetch.
const hasTauriBridge = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
const isBrowserPage =
  typeof window !== "undefined" &&
  typeof document !== "undefined" &&
  typeof fetch === "function";
// Страницу отдал сам телефонный вход (`GET /` у lan::http) — она и в окне
// приложения обязана говорить по HTTP: в окне существуют ОБА моста, и догадка
// «по origin» тут ошибается (task 01a1bf78, REQ-QRAPP-02 AC5). Признак ставит
// сервер, который эту страницу отдал.
const lanShell =
  typeof window !== "undefined" &&
  (window as unknown as { __DEVAI_LAN__?: boolean }).__DEVAI_LAN__ === true;
const useRpc = lanShell || (isBrowserPage && !hasTauriBridge);

/// Сторож связи с домом нужен только странице, которую отдала машина: и в
/// браузере, и в окне приложения это ОДНА И ТА ЖЕ страница — она сама спрашивает
/// `/pair` (native-половине сеть запрещена гейтом `no-network`, задача
/// 01a1bf78). Локальная страница приложения (`pairingShell`) дома не показывает,
/// ей сторож не нужен.
export const pageWatchesPairing = useRpc;

/// Это СВОЯ страница приложения (tauri.localhost), а не отданная машиной: у
/// неё есть мост в Rust, и только она проводит приглашение (см. pairingNative).
/// Машинная страница — чужой origin, моста у неё нет по построению Tauri.
export const pairingShell = hasTauriBridge && !lanShell;

/// Телефонный клиент: у него своего дома быть не может, поэтому «сервер не
/// запущен» — это не ошибка, а «ещё не подключён», и приводит к экрану кода.
export const isPhoneClient = () =>
  typeof navigator !== "undefined" && /Android|iPhone|iPad|iPod/i.test(navigator.userAgent);

/// POST /rpc: сервер уже знает сессию по HttpOnly-cookie, поэтому токена в
/// JS нет вовсе (он живёт в адресе ровно один раз — при сканировании).
async function rpc<T>(operation: string, args?: Record<string, unknown>): Promise<T> {
  const request: RpcRequest = { op: operation, args: args ?? {} };
  let response: Response;
  try {
    response = await fetch("./rpc", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(request),
    });
  } catch {
    // Оборванная связь — это либо «отключить» на машине, либо смена сети
    // (REQ-LAN-08 AC2): честное сообщение вместо вечного ожидания.
    throw {
      code: "lan_unreachable",
      message: "связь с машиной потеряна — доступ выключен или сменилась сеть",
    };
  }
  if (response.status === 401 || response.status === 403) {
    throw {
      code: "lan_unauthorized",
      message: "доступ с телефона закрыт — откройте страницу по новому коду",
    };
  }
  const body = (await response.json()) as RpcResponse<T>;
  if (!body.ok || body.error) {
    throw body.error ?? { code: "ipc", message: "пустой ответ машины" };
  }
  return body.data as T;
}

/// ОДНА дверь платформы: операция по имени и её аргументы. Окно зовёт
/// `platform_call`, телефон постит `{op, args}` в `/rpc`, который пересылает
/// их тому же серверу.
export const callOperation = <T,>(
  operation: string,
  args?: Record<string, unknown>,
): Promise<T> =>
  useRpc
    ? rpc<T>(operation, args)
    : tauriInvoke<T>("platform_call", { operation, args: args ?? {} });

/// Машинная команда этого процесса (не операция платформы): выбор папки,
/// трей, LAN-доступ, адрес потока. Объявлена отдельно, чтобы смешение дверей
/// осталось видимым.
///
/// Экспортируется для `pairingNative.ts`: приглашение — не чтение данных, но
/// IPC-дверь остаётся одной (выбор транспорта и адрес машины решаются здесь).
export const invoke = <T,>(command: string, params?: Record<string, unknown>): Promise<T> =>
  useRpc ? rpc<T>(command, params) : tauriInvoke<T>(command, params);

/// Какой транспорт говорит этот экран: HTTP машины (`/rpc`, `/events`,
/// `/session` — телефон и отданная машиной страница) или IPC окна. Поток и
/// приглашение выбирают адрес по этому же признаку, чтобы «окно» и «телефон»
/// не разошлись в том, куда они ходят.
export const isRpcTransport = (): boolean => useRpc;

/// Факты сессии: в окне — машинная команда, на телефоне — `GET /session` той
/// же машины (статусная строка страницы, а не доменные данные).
async function sessionInfo(): Promise<SessionInfo> {
  if (!useRpc) return tauriInvoke<SessionInfo>("session_info");
  let response: Response;
  try {
    response = await fetch("./session", { credentials: "include" });
  } catch {
    throw {
      code: "lan_unreachable",
      message: "связь с машиной потеряна — доступ выключен или сменилась сеть",
    };
  }
  if (response.status === 401 || response.status === 403) {
    throw {
      code: "lan_unauthorized",
      message: "доступ с телефона закрыт — откройте страницу по новому коду",
    };
  }
  return (await response.json()) as SessionInfo;
}

/// Операции, после которых карточка показывает ПЕРЕЧИТАННОЕ состояние: акт
/// возвращает запись платформы, а карточка рисует опубликованный вид. Два
/// вызова по имени — композиция КЛИЕНТА из двух операций, а не своё состояние.
async function writeThen<T>(
  operation: string,
  args: Record<string, unknown>,
  read: () => Promise<T>,
): Promise<T> {
  await callOperation<unknown>(operation, args);
  return read();
}

export const api = {
  sessionInfo,
  registryOperations: () => invoke<OpDescriptor[]>("registry_operations"),

  projectsList: () => callOperation<Project[]>("project.list", {}),
  projectGet: (id_or_name: string) => callOperation<Project | null>("project.get", { id_or_name }),

  tasksList: () => callOperation<Task[]>("task.list", {}),
  // Постановка задачи из окна — та же операция, что `devai task new`:
  // задача рождается в DRAFT, платформа владеет ею с рождения.
  // Зависимости объявляются явно пустыми: форма входа их знает, и «я их не
  // указал» должно означать «их нет», а не «поле забыли».
  taskNew: (title: string, description: string, project_id: string | null) =>
    callOperation<TaskCreated>("task.create", {
      title,
      description,
      project_id,
      parent: [],
      blocked_by: [],
    }),
  // Запуск поставленной задачи: DRAFT → STATEMENT, тот же акт `task start`.
  taskStart: (id_prefix: string) =>
    writeThen("task.start", { id_prefix }, () =>
      callOperation<StatusView>("task.status", { id_prefix }),
    ),
  taskGet: (id_prefix: string) => callOperation<Task>("task.get", { id_prefix }),
  taskStatus: (id_prefix: string) => callOperation<StatusView>("task.status", { id_prefix }),
  // Секция подписи спеки на гейте APPROVAL (REQ-SIGN-07): один read на всю
  // карточку и две мутации — те же акты платформы, что `devai task
  // approve/reject` (REQ-SIGN-05). Ответ — перечитанная подпись, не патч.
  taskSignature: (id_prefix: string) =>
    callOperation<SignatureView>("task.signature", { id_prefix }),
  taskApprove: (id_prefix: string, rationale: string | null) =>
    writeThen("task.approve", { id_prefix, rationale }, () =>
      callOperation<SignatureView>("task.signature", { id_prefix }),
    ),
  taskReject: (id_prefix: string, rationale: string | null) =>
    writeThen("task.reject", { id_prefix, rationale }, () =>
      callOperation<SignatureView>("task.signature", { id_prefix }),
    ),
  // Гейт качества (REQ-QG-01): те же операции, что `devai task accept|return`;
  // ответ — ПЕРЕЧИТАННЫЙ статус с публичным `quality_gate`, локального патча нет.
  taskAccept: (id_prefix: string, rationale: string | null) =>
    writeThen("task.accept", { id_prefix, rationale }, () =>
      callOperation<StatusView>("task.status", { id_prefix }),
    ),
  /** Влитие ветки задачи в baseline — ТОТ ЖЕ акт, что `devai task merge`:
   *  операция `task.merge` СЕРВЕРА (git-действие у сервера, REQ-SRV-05 AC4);
   *  окно только называет операцию и рисует ответ, своей реализации git нет. */
  taskMerge: async (id_prefix: string, rationale: string | null): Promise<MergeOutcome> => {
    const r = await callOperation<{
      branch: string;
      workspace: string;
      head_before: string;
      head_after: string;
    }>("task.merge", { id_prefix, workspace: null, rationale });
    return {
      branch: r.branch,
      commit: r.head_after,
      text: `merged ${r.branch} into ${r.workspace}  ${r.head_before} → ${r.head_after}`,
    };
  },
  /** Очередь вливания (task 01a1a40a): те же шесть операций, что `devai merge`:
   *  очередь, подготовка в ОТДЕЛЬНОМ дереве, чтение набора, подпись, вливание
   *  и ответ на смысловую остановку. Подпись и вливание сервер сам отказывает
   *  не-человеческой сессии — окно только называет операцию. */
  mergeQueue: (workspace: string) =>
    callOperation<MergeQueueView>("merge.queue", { workspace }),
  mergePrepare: (workspace: string) =>
    callOperation<MergePrepareView>("merge.prepare", { workspace }),
  mergeShow: (run: string | null) =>
    callOperation<MergePreviewView>("merge.preview", { run }),
  mergeSign: (run: string, rationale: string) =>
    writeThen("merge.sign", { run, rationale }, () =>
      callOperation<MergePreviewView>("merge.preview", { run }),
    ),
  mergeApply: (run: string, rationale: string) =>
    writeThen("merge.apply", { run, rationale }, () =>
      callOperation<MergePreviewView>("merge.preview", { run: run ?? null }),
    ),
  mergeAnswer: (run: string, task: string, answer: string) =>
    writeThen("merge.answer", { run, task, answer }, () =>
      callOperation<MergePreviewView>("merge.preview", { run }),
    ),
  taskReturn: (id_prefix: string, rationale: string | null) =>
    writeThen("task.return", { id_prefix, rationale }, () =>
      callOperation<StatusView>("task.status", { id_prefix }),
    ),
  taskUnreturn: (id_prefix: string, rationale: string | null) =>
    writeThen("task.unreturn", { id_prefix, rationale }, () =>
      callOperation<StatusView>("task.status", { id_prefix }),
    ),
  taskProgress: (id_prefix: string) => callOperation<ProgressView>("task.progress", { id_prefix }),
  taskDependencies: (id_prefix: string) =>
    callOperation<DependenciesView>("task.dependencies", { id_prefix }),
  taskReport: (id_prefix: string) => callOperation<QualityReportView>("task.report", { id_prefix }),
  taskEvents: (id_prefix: string, limit: number | null) =>
    callOperation<WorkflowEvent[]>("task.events", { id_prefix, limit }),
  taskDecisions: (id_prefix: string) =>
    callOperation<Decision[]>("task.decisions", { id_prefix }),
  taskActive: () => callOperation<ActiveSnapshot>("task.active", {}),
  // `execution` сужает диапазон до коммита ВЫБРАННОГО прогона — иначе все
  // прогоны показывают работу последнего.
  taskWorkspaceChanges: (id_prefix: string, execution: string | null = null) =>
    callOperation<WorkspaceChangesView>("task.workspace_changes", { id_prefix, execution }),
  taskWorkspaceDiff: (id_prefix: string, path: string, execution: string | null = null) =>
    callOperation<WorkspaceDiffView>("task.workspace_diff", { id_prefix, path, execution }),
  // тот же diff с полным контекстом файла: по нему окно разворачивает
  // скрытые строки, не пересчитывая git
  taskWorkspaceDiffFull: (id_prefix: string, path: string, execution: string | null = null) =>
    callOperation<WorkspaceDiffView>("task.workspace_diff_full", { id_prefix, path, execution }),

  artifactsList: (id_prefix: string) =>
    callOperation<ArtifactView[]>("artifact.list", { id_prefix }),
  /** Отображение содержимого: текст, а для двоичного — факт размера. */
  artifactContent: (artifact_id: string) =>
    invoke<ArtifactContent>("artifact_content", { artifact_id }),

  questionsList: (id_prefix: string) => callOperation<Question[]>("question.list", { id_prefix }),
  // Ответ на вопрос платформы — тот же акт, что `devai question answer`.
  // Возвращается ПЕРЕЧИТАННЫЙ статус: карточка не собирает состояние сама.
  questionAnswer: (id_prefix: string, question_id: string, text: string) =>
    writeThen("question.answer", { question_id, text }, () =>
      callOperation<StatusView>("task.status", { id_prefix }),
    ),
  // Отмена задачи — тот же акт, что `devai task cancel`: причина и автор
  // остаются в истории, строка не исчезает.
  taskCancel: (id_prefix: string, reason: string | null) =>
    writeThen("task.cancel", { id_prefix, reason }, () =>
      callOperation<StatusView>("task.status", { id_prefix }),
    ),
  // Возврат в работу: тот же акт, что `devai task resume` — платформа помнит
  // стадию, на которой дело закрыли.
  taskResume: (id_prefix: string) =>
    writeThen("task.resume", { id_prefix }, () =>
      callOperation<StatusView>("task.status", { id_prefix }),
    ),
  // Пройти путь заново с шага и переписать постановку: акты человека, причина
  // обязательна — журнал должен объяснять, зачем путь пройден дважды.
  taskRewind: (id_prefix: string, to: string, reason: string) =>
    writeThen("task.rewind", { id_prefix, to, reason }, () =>
      callOperation<StatusView>("task.status", { id_prefix }),
    ),
  taskRestate: (
    id_prefix: string,
    title: string | null,
    description: string | null,
    reason: string,
  ) =>
    writeThen("task.restate", { id_prefix, title, description, reason }, () =>
      callOperation<StatusView>("task.status", { id_prefix }),
    ),
  // Строки статуса агентов (задача 01a1b60c, REQ-AF-07): одна фраза платформы
  // на агента — окно ничего не собирает и не перефразирует.
  agentStatuses: () => callOperation<AgentStatusView[]>("agent.status", {}),
  executionsList: (task: string | null) => callOperation<ExecutionView[]>("exec.list", { task }),
  // Перезапуск мёртвого исполнения (REQ-LV-05 AC3): та же операция платформы,
  // что `devai task run` — она сама снимает доказанно мёртвого владельца и
  // запускает по обычным правилам. Ответ несёт готовую фразу `line`.
  taskRun: (id_prefix: string, agent: string | null, force_reaudit: boolean) =>
    callOperation<RunStartOutcome>("task.run", { id: id_prefix, agent, force_reaudit }),
  // Правила оценки дома: то, чем судит качество (профиль оценки как данные).
  evaluationRules: () => callOperation<RulebookView>("eval.rules", {}),
  /** Дифф одного файла живого дерева (незакоммиченные правки). */
  workspaceLiveDiff: (id_prefix: string, path: string) =>
    callOperation<LiveDiffView>("task.workspace_live_diff", { id_prefix, path }),
  /** Живое рабочее дерево задачи: изменённые файлы прямо сейчас. */
  workspaceLive: (id_prefix: string) =>
    callOperation<LiveWorktreeView>("task.workspace_live", { id_prefix }),
  /** Одна строка исполнения: статус, класс и текст отказа. */
  execGet: (exec_id: string) => callOperation<ExecRow>("exec.get", { exec_id }),
  /** Консоль прогона: то, что роль пишет в свои потоки. */
  execTranscript: (id_prefix: string, execution: string) =>
    callOperation<ExecTranscriptView>("exec.transcript", { id_prefix, execution }),
  /** «Продолжить»: тот же шаг, но роль открывает сессию прошлого прогона —
   *  контекст остаётся, токены не тратятся на повторное выяснение. */
  execContinue: (exec_id: string) => callOperation<RunStartOutcome>("exec.continue", { exec_id }),
  taskUsage: (id_prefix: string) => callOperation<TaskUsageView>("task.usage", { id_prefix }),
  // Экран расхода (REQ-USG-08): один снимок — сутки, месяц, топ-задачи, прогноз.
  usageOverview: () => callOperation<UsageOverviewView>("usage.overview", {}),
  /** Бюджеты дома как они объявлены (то же, что печатает `devai budget`). */
  usageLimits: () => callOperation<BudgetLimits>("usage.budget", {}),
  /** Объявить бюджеты — акт человека: причина обязательна, числа уходят в
   *  декларацию дома и в историю. `null` = не менять уровень, `0` = без лимита. */
  usageBudgetSet: (run: number | null, task: number | null, day: number | null, reason: string) =>
    callOperation<BudgetLimits>("usage.budget_set", { run, task, day, reason }),
  // Расход по разрезу за период (REQ-USG-03): те же цифры, что у CLI.
  usageSummary: (period: string, group_by: string, task: string | null) =>
    callOperation<UsageSummaryView>("usage.summary", { period, group_by, task }),
  // Кусок исходника на коммите по ссылке «путь:строки».
  sourceSlice: (id_prefix: string, rev: string, path: string, from: number, to: number) =>
    callOperation<SourceSliceView>("source.slice", { id_prefix, rev, path, from, to }),
  execCancel: (exec_id: string, reason: string | null) =>
    callOperation<ExecutionView>("exec.cancel", { exec_id, reason }),
  executionLiveness: (exec_id: string) =>
    callOperation<LivenessView>("exec.liveness", { exec_id }),

  // Секция ожидания человека (REQ-GATE-01..10): один снимок — строки
  // гейтов, остановленные, справочные заметки и бейдж на нём же. Чтение —
  // одна операция `inbox.snapshot`, композиция секции — машинная (отображение).
  // Публикуемая операция называется `inbox.snapshot`: прежнее имя `inbox_view`
  // в реестре не публиковалось, и телефон отвечал `unknown_operation`
  // (живой факт 26.11).
  inboxView: () => invoke<WaitSnapshot>("inbox.snapshot"),

  // Раздел связок модели (REQ-MS-07): ОДИН read на весь экран и две
  // записи — проба и переключение. Те же операции, что `devai model …`.
  modelSnapshot: () => callOperation<ModelSnapshot>("model.snapshot", {}),
  modelProbe: (bundle_id: string) => callOperation<ProbeView>("model.probe", { bundle_id }),
  modelSwitch: (bundle_id: string, reason: string) =>
    callOperation<SwitchResultView>("model.switch", { bundle_id, reason }),
  // Авторская поверхность связок (REQ-MC-01..09): идентификатор новой
  // связки считает СЕРВЕР (ASM-9), проверка черновика и три записи в тот
  // же файл, который читает консоль.
  modelBundleHandle: (label: string) =>
    callOperation<BundleHandleView>("model.bundle_handle", { label }),
  modelBundleCheck: (input: BundleFormInput) =>
    callOperation<ProbeView>("model.bundle_check", { ...input }),
  modelBundleCreate: (input: BundleFormInput) =>
    callOperation<BundleMutationView>("model.bundle_create", { ...input }),
  modelBundleUpdate: (input: BundleFormInput) =>
    callOperation<BundleMutationView>("model.bundle_update", { ...input }),
  modelBundleDelete: (bundle_id: string, file_revision: string) =>
    callOperation<BundleMutationView>("model.bundle_delete", { bundle_id, file_revision }),

  // --- homes registry (REQ-HOME-01…09) ---
  // Чтение и регистрация — операции; включение и активация меняют дом,
  // который СМОТРИТ это окно, поэтому остаются машинными командами.
  homesList: () => callOperation<HomeRecord[]>("home.list", {}),
  homesAdd: (path: string) => callOperation<HomeRecord>("home.add", { path }),
  homesSetEnabled: (path: string, enabled: boolean) =>
    invoke<HomeRecord[]>("homes_set_enabled", { path, enabled }),
  homesActivate: (path: string) => invoke<SessionInfo>("homes_activate", { path }),
  projectsAll: (home: string | null) =>
    callOperation<HomeRecordsView<Project>[]>("home.projects_all", { home }),
  tasksAll: (home: string | null) =>
    callOperation<HomeRecordsView<Task>[]>("home.tasks_all", { home }),

  // --- доступ с телефона (task 01a1be98, REQ-LAN-01…09) ---
  // Один снимок состояния + управляющие действия — машинные команды машины,
  // которая делится собой; на телефоне они не нужны и не вызываются.
  lanStatus: () => invoke<LanStatus>("lan_status"),
  lanEnable: () => invoke<LanStatus>("lan_enable"),
  lanDisable: () => invoke<LanStatus>("lan_disable"),
  lanNewInvite: () => invoke<LanStatus>("lan_new_invite"),
  /** Выдать код конкретной просьбе телефона (одно нажатие человека). */
  lanGrantInvite: (id: string) => invoke<LanStatus>("lan_grant_invite", { id }),
  lanDisconnect: (id: string) => invoke<LanStatus>("lan_disconnect", { id }),
};

export function toUiError(e: unknown): UiError {
  if (e && typeof e === "object" && "code" in e && "message" in e) {
    return e as UiError;
  }
  return { code: "ipc", message: String(e) };
}
