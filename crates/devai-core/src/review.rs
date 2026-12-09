//! Отчёт проверки как ДАННЫЕ: замечания с их весом и решение о следующем шаге.
//!
//! Круг «анализ → проверка» решается ОДИН раз, на стороне продюсера, по
//! телу опубликованного отчёта: у каждого замечания есть вес
//! (`blocker` / `major` / `minor` / `info`), и вес — единственное, что
//! двигает задачу. Вердикт ревьюера сам никуда не ведёт (он остаётся фактом
//! в журнале), поэтому читатель никогда не выводит «что дальше» из текста
//! вердикта: это было бы второе мнение о том же самом.
//!
//! Модуль чистый: он разбирает тело отчёта по объявленной форме контракта и
//! отвечает на вопросы «сколько блокеров», «какие пункты выбраны», «какой
//! это круг». Ни состояний, ни записи здесь нет — команды движения живут в
//! [`crate::workflow`].

use serde::Deserialize;

use crate::error::{CoreError, CoreResult};
use crate::types::{Decision, WorkflowEvent, decision_kind, event_kind, json_field};

/// Закрытый перечень весов замечания — тот же, что в форме отчёта проверки.
pub const SEVERITIES: [&str; 4] = ["blocker", "major", "minor", "info"];

/// Вес замечания. Блокер крутит следующий круг всегда; мажор — только когда
/// это включено настройкой задачи; минор и информационное — никогда.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Blocker,
    Major,
    Minor,
    Info,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::Major => "major",
            Self::Minor => "minor",
            Self::Info => "info",
        }
    }

    /// Слово веса из тела отчёта; неизвестное — `None` (вызывающий отвечает
    /// громко, а не подставляет «самое мягкое»).
    pub fn parse(text: &str) -> Option<Self> {
        let w = text.trim().to_ascii_lowercase();
        [Self::Blocker, Self::Major, Self::Minor, Self::Info]
            .into_iter()
            .find(|s| s.as_str() == w)
    }
}

/// Одно замечание отчёта. `number` — номер пункта в порядке тела отчёта,
/// начиная с 1: это ТОТ номер, который человек называет в ответе, и тот же
/// номер попадает на вход аналитика следующим кругом.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub number: usize,
    pub severity: Severity,
    pub requirement_ref: Option<String>,
    pub description: String,
}

impl Finding {
    /// Строка замечания для цитирования ролью: вес, ссылка на требование (если
    /// есть) и текст — в том виде, в каком их записал проверяющий.
    pub fn quoted(&self) -> String {
        let mut line = format!("{}. [{}]", self.number, self.severity.as_str());
        if let Some(r) = self
            .requirement_ref
            .as_deref()
            .filter(|r| !r.trim().is_empty())
        {
            line.push_str(&format!(" {r}"));
        }
        line.push_str(&format!(" — {}", self.description.trim()));
        line
    }
}

/// Тело отчёта проверки в той части, которая решает круг. Остальные поля
/// (вердикт, сводка, объяснение для человека, отпечатки спеки) — не дело
/// этого разбора: они не двигают задачу.
#[derive(Deserialize)]
struct Body {
    #[serde(default)]
    findings: Vec<RawFinding>,
}

#[derive(Deserialize)]
struct RawFinding {
    #[serde(default)]
    severity: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    requirement_ref: Option<String>,
}

/// Замечания опубликованного отчёта, по порядку и с номерами с 1.
///
/// Форма не распознана или вес вне объявленного перечня — громкая ошибка:
/// тихо прочитать «ноль блокеров» из тела, которое не является отчётом,
/// значит молча отправить задачу человеку вместо круга.
pub fn parse_findings(body: &[u8]) -> CoreResult<Vec<Finding>> {
    let doc: Body = serde_json::from_slice(body).map_err(|e| {
        CoreError::guard(format!(
            "тело отчёта проверки не распознано как объявленная форма: {e}"
        ))
    })?;
    let mut out = Vec::with_capacity(doc.findings.len());
    for (i, raw) in doc.findings.iter().enumerate() {
        let number = i + 1;
        let severity = Severity::parse(&raw.severity).ok_or_else(|| {
            CoreError::guard(format!(
                "пункт {number} отчёта проверки: вес `{}` не из объявленного перечня ({})",
                raw.severity,
                SEVERITIES.join(", ")
            ))
        })?;
        out.push(Finding {
            number,
            severity,
            requirement_ref: raw
                .requirement_ref
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_string),
            description: raw.description.clone(),
        });
    }
    Ok(out)
}

/// Числа отчёта, которые решают круг и которые человек видит в вопросе.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub findings: usize,
    pub blockers: usize,
    pub majors: usize,
}

impl Counts {
    pub fn of(findings: &[Finding]) -> Self {
        Self {
            findings: findings.len(),
            blockers: findings
                .iter()
                .filter(|f| f.severity == Severity::Blocker)
                .count(),
            majors: findings
                .iter()
                .filter(|f| f.severity == Severity::Major)
                .count(),
        }
    }

    /// Есть ли причина открыть следующий круг САМОЙ, без вопроса человеку.
    pub fn opens_round(self, major_triggers_cycle: bool) -> bool {
        self.blockers > 0 || (major_triggers_cycle && self.majors > 0)
    }
}

/// Что платформа делает с отчётом проверки: сама открывает следующий круг
/// или спрашивает человека. Третьего нет — вердикт сам никуда не ведёт.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundDecision {
    /// Круг открывается платформой: задача возвращается в анализ и аналитик
    /// запускается тем же ходом.
    StartRound,
    /// Круг не открывается: блокирующих замечаний нет, задача ждёт слова
    /// человека (вернуть в анализ / на подпись).
    AskHuman,
}

/// Решение по замечаниям отчёта. `major_triggers_cycle` — настройка ЗАДАЧИ
/// (по умолчанию выключена): мажорные замечания участвуют в условии только
/// когда человек её включил.
pub fn decide(findings: &[Finding], major_triggers_cycle: bool) -> RoundDecision {
    if Counts::of(findings).opens_round(major_triggers_cycle) {
        RoundDecision::StartRound
    } else {
        RoundDecision::AskHuman
    }
}

/// Пункты отчёта, которые уезжают на вход аналитика следующим кругом.
///
/// Выбор человека — закон: названы номера, значит только они (в порядке
/// отчёта). Выбора нет (круг открыт блокерами) — все блокеры и, если
/// настройка включена, все мажорные.
pub fn round_items<'a>(
    findings: &'a [Finding],
    selected: Option<&[usize]>,
    major_triggers_cycle: bool,
) -> Vec<&'a Finding> {
    match selected.filter(|s| !s.is_empty()) {
        Some(numbers) => findings
            .iter()
            .filter(|f| numbers.contains(&f.number))
            .collect(),
        None => findings
            .iter()
            .filter(|f| {
                f.severity == Severity::Blocker
                    || (major_triggers_cycle && f.severity == Severity::Major)
            })
            .collect(),
    }
}

/// Номер круга, который сейчас проверяется: сколько кругов уже открывали,
/// плюс один. Считается по append-only журналу — отдельного поля нет, а
/// запомненное в событии число дальше читают как факт.
pub fn next_round(events: &[WorkflowEvent]) -> u32 {
    let started = events
        .iter()
        .filter(|e| e.kind == event_kind::REVIEW_CYCLE_STARTED)
        .count();
    started as u32 + 1
}

/// Включена ли настройка «мажорные тоже крутят круг»: последнее решение
/// задачи этого вида. Нет решения — выключено (по умолчанию).
pub fn major_triggers_cycle(decisions: &[Decision]) -> bool {
    decisions
        .iter()
        .rev()
        .find(|d| d.kind == decision_kind::REVIEW_CYCLE_POLICY)
        .and_then(|d| d.payload.get(json_field::MAJOR_TRIGGERS_CYCLE))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Что из записанного круга попадает на вход роли: выбранные человеком номера
/// пунктов и настройка «мажорные тоже крутят круг».
///
/// Оба поля читаются из payload САМОГО события круга — так их записал
/// продюсер; отсутствие поля означает «выбора нет / настройка выключена» (так
/// записан автокруг), и ничего не додумывается.
pub fn input_scope(payload: &serde_json::Value) -> (Vec<usize>, bool) {
    let selected = payload
        .get(json_field::SELECTED)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_u64())
                .map(|v| v as usize)
                .collect::<Vec<usize>>()
        })
        .unwrap_or_default();
    let major = payload
        .get(json_field::MAJOR_TRIGGERS_CYCLE)
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    (selected, major)
}

/// Факты одного круга, записанные продюсером: они едут в событие, в вопрос,
/// в решение и в доставку контекста — один набор чисел на все поверхности.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoundFacts {
    pub round: u32,
    pub counts: Counts,
    pub major_triggers_cycle: bool,
    /// Номера пунктов, выбранных человеком; пусто на автокруге.
    pub selected: Vec<usize>,
}

impl RoundFacts {
    pub fn new(round: u32, counts: Counts, major_triggers_cycle: bool) -> Self {
        Self {
            round,
            counts,
            major_triggers_cycle,
            selected: Vec::new(),
        }
    }

    /// Те же факты с выбором человека (ответ «вернуть в анализ 1,3»).
    pub fn with_selection(mut self, selected: Vec<usize>) -> Self {
        self.selected = selected;
        self
    }

    /// payload события/вопроса/решения — ОДИН словарь для всех трёх.
    pub fn payload(&self) -> serde_json::Value {
        serde_json::json!({
            (json_field::ROUND): self.round,
            (json_field::FINDINGS): self.counts.findings,
            (json_field::BLOCKERS): self.counts.blockers,
            (json_field::MAJORS): self.counts.majors,
            (json_field::SELECTED): self.selected,
            (json_field::MAJOR_TRIGGERS_CYCLE): self.major_triggers_cycle,
        })
    }

    /// Факты из записанного payload. Числа не угадываются: битый payload —
    /// типизированный отказ, иначе вопрос ответился бы «нулём блокеров» и
    /// решение человека легло бы в журнал ложью.
    pub fn from_payload(payload: &serde_json::Value) -> CoreResult<Self> {
        let number = |field: &str| -> CoreResult<u32> {
            payload
                .get(field)
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .ok_or_else(|| {
                    CoreError::guard(format!(
                        "гейт круга: в записанном payload нет числа `{field}` — читать нечего"
                    ))
                })
        };
        let selected = payload
            .get(json_field::SELECTED)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_u64())
                    .map(|v| v as usize)
                    .collect::<Vec<usize>>()
            })
            .unwrap_or_default();
        Ok(Self {
            round: number(json_field::ROUND)?,
            counts: Counts {
                findings: number(json_field::FINDINGS)? as usize,
                blockers: number(json_field::BLOCKERS)? as usize,
                majors: number(json_field::MAJORS)? as usize,
            },
            major_triggers_cycle: payload
                .get(json_field::MAJOR_TRIGGERS_CYCLE)
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            selected,
        })
    }
}
