//! Devai domain core: entities, workflow state machine and sovereignty
//! rules. This crate performs no IO: persistence lives in `devai-store`,
//! interfaces (CLI / REST / MCP) only translate user intent into commands
//! and render domain results.

pub mod agent_failure;
pub mod contract_shape;
pub mod error;
pub mod graph;
pub mod inbox;
pub mod process;
pub mod review;
pub mod types;
pub mod vocab;
pub mod workflow;

pub use agent_failure::class as agent_failure_class;
pub use error::{CoreError, CoreResult};
pub use inbox::{InboxWaitPolicy, WaitGroup, WaitStatePolicy, WaitVariant};
pub use process::{HoldKind, Process, ProcessState, Target};
pub use types::{
    AgentInstance, Artifact, ArtifactKind, ArtifactStatus, ContractRef, DataCategory, Decision,
    DependencyKind, DependencyNode, EpicVertex, EventDraft, ExecutionStatus, Id, Project, Question,
    QuestionStatus, RoleDefinition, RoleExecution, Task, TaskDependency, TaskState, Timestamp,
    Verdict, WorkflowEvent, json_array, json_field, json_parse, json_string, new_id,
    review_cycle_answer,
};
pub use workflow::{
    Mutation, allowed_ops, check_execution_allowed, effective_blockers, open_blockers,
    override_covers,
};
