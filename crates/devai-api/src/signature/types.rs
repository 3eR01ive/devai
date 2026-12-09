//! The wire shapes of the signature read-plane (REQ-SIGN-07/11/13). Plain
//! data: every field is a stored fact or a projection over one, never a
//! re-derivation (store-is-cache). Mirrored by `frontend/src/types.ts`.

use chrono::{DateTime, Utc};
use devai_core::types::{Artifact, TaskState};
use schemars::JsonSchema;
use serde::Serialize;

use super::body::BodyProblem;
use super::review::ReviewParagraphSource;
use super::spec::{ParagraphSource, RequirementView};

/// The APPROVAL signature card's spec projection (REQ-SIGN-07).
#[derive(Serialize, Clone, Debug, serde::Deserialize, JsonSchema)]
pub struct SpecView {
    pub artifact: Artifact,
    pub current: bool,
    pub human_paragraph: Option<String>,
    pub paragraph_source: ParagraphSource,
    pub requirements: Vec<RequirementView>,
    pub requirements_note: Option<String>,
    pub open_questions: Vec<String>,
    pub unavailable_note: Option<String>,
}

/// The reviewer block of the signature card (REQ-SIGN-11): the verdict is
/// the token AS STORED IN THE REPORT (never derived from the task state),
/// the paragraph is the report's own human paragraph or its stored summary.
#[derive(Serialize, Clone, Debug, serde::Deserialize, JsonSchema)]
pub struct ReviewView {
    pub artifact: Artifact,
    pub current: bool,
    pub verdict: Option<String>,
    pub human_paragraph: Option<String>,
    pub paragraph_source: ReviewParagraphSource,
    pub note: Option<String>,
}

/// The two signature acts (REQ-SIGN-06). A CLOSED set, typed: a third act
/// cannot appear as a bare string, and the UI words are pinned against
/// [`SignatureKind::ALL`] by the section's parity test (rework R3).
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignatureKind {
    Approval,
    Rejection,
}

impl SignatureKind {
    /// Every act the answer can carry — the set the UI dictionary mirrors.
    pub const ALL: [Self; 2] = [Self::Approval, Self::Rejection];
}

/// The CLI prints the same word the wire carries. The two spellings are
/// pinned together by `the_display_words_are_the_wire_tokens`.
impl std::fmt::Display for SignatureKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Approval => "approval",
            Self::Rejection => "rejection",
        })
    }
}

/// Where the stored act was read from (REQ-SIGN-06 AC4). Closed for the same
/// reason as [`SignatureKind`].
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignatureSource {
    Decision,
    Event,
}

impl SignatureSource {
    /// Every source the answer can carry — the set the UI dictionary mirrors.
    pub const ALL: [Self; 2] = [Self::Decision, Self::Event];
}

/// Same rule as [`SignatureKind`]: the printed word is the wire token, and
/// `the_display_words_are_the_wire_tokens` holds the two together.
impl std::fmt::Display for SignatureSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Decision => "decision",
            Self::Event => "event",
        })
    }
}

/// The result of a signature act (REQ-SIGN-06): the newest stored fact among
/// the decision rows and the events of the act.
#[derive(Serialize, Clone, Debug, serde::Deserialize, JsonSchema)]
pub struct SignatureFact {
    pub kind: SignatureKind,
    pub actor: String,
    pub at: DateTime<Utc>,
    pub rationale: Option<String>,
    /// Only from decision.refs → artifact REQUIREMENTS_SPEC → seq
    /// (REQ-SIGN-06 AC3); an unresolvable ref is `null`, never a guess.
    pub spec_seq: Option<u32>,
    pub source: SignatureSource,
}

/// The human diff of one field line (REQ-SIGN-13).
#[derive(Serialize, Clone, Debug, PartialEq, Eq, serde::Deserialize, JsonSchema)]
pub struct DiffLine {
    /// "+" added, "-" removed, " " unchanged context.
    pub mark: String,
    /// The readable field the line belongs to («абзац», «REQ-1», «AC»…).
    pub label: String,
    pub text: String,
}

/// Why a field diff could not be computed: which side(s) failed and how.
/// Typed so a consumer branches instead of parsing the sentence (rework R8).
#[derive(Serialize, Clone, Debug, PartialEq, Eq, serde::Deserialize, JsonSchema)]
pub struct DiffRefusal {
    /// The refusal of the previous version, when it was that side.
    pub previous: Option<BodyProblem>,
    /// The refusal of the presented version, when it was that side.
    pub current: Option<BodyProblem>,
}

/// What ONE side of the diff actually carries in the paragraph slot (rework
/// R1). The paragraph fields are compared only when BOTH sides carry their
/// own stored `human_paragraph`; a version without one is NOT an empty
/// paragraph — its text is unknown, and the card's business-description
/// fallback must never be printed as that version's own text.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffParagraphState {
    /// The version's own stored `human_paragraph` — comparable text.
    Stored,
    /// A READABLE body without `human_paragraph` (a spec before the
    /// paragraph protocol): the fallback is a labelled stand-in, not the
    /// version's paragraph.
    PreProtocol,
    /// The body never became a document.
    Unreadable,
}

impl DiffParagraphState {
    /// Every state the diff can carry — the set the section's dictionary is
    /// pinned against (the labels parity test reads this).
    pub const ALL: [Self; 3] = [Self::Stored, Self::PreProtocol, Self::Unreadable];
}

/// The CLI prints the same word the wire carries; the two spellings are held
/// together by `the_display_words_are_the_wire_tokens`.
impl std::fmt::Display for DiffParagraphState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Stored => "stored",
            Self::PreProtocol => "pre_protocol",
            Self::Unreadable => "unreadable",
        })
    }
}

/// The diff of the spec against its previous version, compared by PARSED
/// FIELDS (never by raw JSON lines — reformatting is not a spec change).
#[derive(Serialize, Clone, Debug, serde::Deserialize, JsonSchema)]
pub struct SpecDiff {
    pub paragraph: Vec<DiffLine>,
    pub requirements: Vec<DiffLine>,
    /// What the previous side carries in the paragraph slot (rework R1).
    pub paragraph_previous: DiffParagraphState,
    /// What the current side carries in the paragraph slot.
    pub paragraph_current: DiffParagraphState,
    /// Why the paragraph is absent from a side — one sentence naming the
    /// side(s) and stating that the business-description fallback is not
    /// shown as a version's paragraph.
    pub paragraph_note: Option<String>,
    /// Set when the comparison was refused: an unreadable body is never
    /// shown as an empty version (rework R3).
    pub refusal: Option<DiffRefusal>,
    /// The human sentence of `refusal` — the block header prints THIS.
    pub note: Option<String>,
}

/// The previous version of the spec plus its field diff. The reason a
/// comparison could not be made travels inside `diff.note` / `diff.refusal`
/// (rework R8: the cause reaches the answer, so no invented diff appears).
#[derive(Serialize, Clone, Debug, serde::Deserialize, JsonSchema)]
pub struct PreviousView {
    pub artifact: Artifact,
    pub diff: SpecDiff,
}

/// The whole `task.signature` answer (REQ-SIGN-07). One read, no per-item
/// `artifact_content`, no second selector.
#[derive(Serialize, Clone, Debug, serde::Deserialize, JsonSchema)]
pub struct SignatureView {
    pub task_id: String,
    pub state: TaskState,
    pub snapshot_at: DateTime<Utc>,
    pub may_approve: bool,
    pub may_approve_denied: Option<String>,
    pub may_reject: bool,
    pub may_reject_denied: Option<String>,
    pub spec: Option<SpecView>,
    pub review: Option<ReviewView>,
    pub review_note: Option<String>,
    pub previous: Option<PreviousView>,
    pub previous_note: Option<String>,
    pub signature: Option<SignatureFact>,
}
