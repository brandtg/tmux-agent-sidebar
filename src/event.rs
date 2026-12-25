mod adapter;
mod kind;

pub use adapter::{EventAdapter, canonical_agent_name, resolve_adapter};
pub use kind::AgentEventKind;

use serde_json::Value;

/// Worktree metadata from Claude Code hook payloads.
/// Present only when the agent is running in a worktree; `None` otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct WorktreeInfo {
    pub name: String,
    pub path: String,
    pub branch: String,
    pub original_repo_dir: String,
}

/// One entry of Claude Code's `background_tasks` array (2.1.x `Stop`
/// payloads): a background shell, subagent, monitor, or workflow still
/// registered when the main conversation ended its response. Only the
/// two fields the run-state handlers decide from are pre-extracted.
#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundTask {
    /// The task kind, e.g. `"subagent"` or `"shell"`.
    pub task_type: String,
    /// The task's lifecycle status as reported on the wire.
    pub status: String,
}

impl BackgroundTask {
    /// `true` when the task is still doing work. Only the wire's
    /// `"running"` status counts: a status the sidebar does not know
    /// must not glue a finished pane into `background` forever, so it
    /// reads as terminal (the conservative direction — the next
    /// `UserPromptSubmit` reclaims the pane either way).
    pub fn is_live(&self) -> bool {
        self.status == "running"
    }

    /// `true` for subagent tasks. Their completion arrives as a
    /// `SubagentStop` drain, so a `Stop` deferral keyed on them has a
    /// writer that resolves it. Other live kinds (shells, monitors)
    /// resolve through the background-shell sweep instead and must not
    /// open the deferred-Stop path.
    pub fn is_subagent(&self) -> bool {
        self.task_type == "subagent"
    }
}

/// Internal event representation. All fields are pre-extracted by the adapter.
/// The core handler never reads raw JSON or checks agent names.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    SessionStart {
        agent: String,
        cwd: String,
        permission_mode: String,
        source: String,
        worktree: Option<WorktreeInfo>,
        agent_id: Option<String>,
        session_id: Option<String>,
    },
    /// Agent-reported session title (opencode `session.created` /
    /// `session.updated`). Written to `@pane_session_title` and rendered
    /// as the row title. Carries only identity fields — it must never
    /// mutate status or attention.
    SessionTitle {
        agent: String,
        cwd: String,
        session_id: Option<String>,
        title: String,
    },
    SessionEnd {
        end_reason: String,
        /// Subagent/teammate id when the SessionEnd came from a child
        /// context sharing the parent's `$TMUX_PANE` (Claude Code).
        agent_id: Option<String>,
        /// Claude Code reports the ending session's id. `None` when the
        /// agent does not provide one — handlers must not treat absence
        /// as a mismatch.
        session_id: Option<String>,
    },
    UserPromptSubmit {
        agent: String,
        cwd: String,
        permission_mode: String,
        prompt: String,
        worktree: Option<WorktreeInfo>,
        agent_id: Option<String>,
        session_id: Option<String>,
    },
    Notification {
        agent: String,
        cwd: String,
        permission_mode: String,
        wait_reason: String,
        /// When true, only refresh pane metadata without changing status/attention.
        /// Used for events like idle_prompt that carry metadata but should not
        /// trigger a visible status change.
        meta_only: bool,
        worktree: Option<WorktreeInfo>,
        agent_id: Option<String>,
        session_id: Option<String>,
    },
    Stop {
        agent: String,
        cwd: String,
        permission_mode: String,
        last_message: String,
        response: Option<String>,
        /// Claude Code 2.1.x `Stop` payloads list every background task
        /// still running when the main conversation ended its response
        /// (`background_tasks`). The turn ending does not mean the work
        /// ending: an async subagent's `SubagentStart` can race this
        /// event, and auto-backgrounded commands never report through
        /// the bg-shell bookkeeping at all. The handler treats live
        /// tasks as live work — the Claude counterpart of Antigravity's
        /// `fullyIdle` gate — so the pane does not drop to done while
        /// the agent is still working.
        background_tasks: Vec<BackgroundTask>,
        worktree: Option<WorktreeInfo>,
        agent_id: Option<String>,
        session_id: Option<String>,
    },
    StopFailure {
        agent: String,
        cwd: String,
        permission_mode: String,
        error: String,
        worktree: Option<WorktreeInfo>,
        agent_id: Option<String>,
        session_id: Option<String>,
    },
    SubagentStart {
        agent_type: String,
        agent_id: Option<String>,
        /// The child's own session id, distinct from the parent-level
        /// `session_id` below. Hermes' `subagent_start` carries both
        /// `child_subagent_id` and `child_session_id`; its stop event
        /// carries only the session id (see [`Self::SubagentStop`]), so
        /// the start handler records this mapping and the stop handler
        /// uses it to find the entry to drain when no subagent id is
        /// available.
        child_session_id: Option<String>,
        session_id: Option<String>,
    },
    SubagentStop {
        agent_type: String,
        agent_id: Option<String>,
        /// The child's own session id — the drain key when `agent_id` is
        /// absent. Hermes' `subagent_stop` wire payload never carries
        /// `child_subagent_id` (only `child_session_id`, `child_role`,
        /// `child_summary`, `child_status`, `tool_call_history`,
        /// `duration_ms`), so without this field every Hermes child stop
        /// would drop unread and its `@pane_subagents` entry would strand
        /// the row as a phantom live subagent forever.
        child_session_id: Option<String>,
        last_message: String,
        transcript_path: String,
        session_id: Option<String>,
    },
    /// A tool call is about to execute (Claude `PreToolUse`). Carries only
    /// identity fields plus the tool name — it is the earliest "the agent
    /// took its next action" signal and must never write an activity-log
    /// entry (`PostToolUse` logs the same call once it resolves).
    ToolStart {
        agent: String,
        cwd: String,
        permission_mode: String,
        tool_name: String,
        worktree: Option<WorktreeInfo>,
        agent_id: Option<String>,
        session_id: Option<String>,
    },
    /// A tool call failed (Claude `PostToolUseFailure`). Same shape as
    /// [`AgentEvent::ToolStart`] plus the upstream `error` text; the
    /// handler writes a feed entry only — a failed tool does not end the
    /// turn.
    ToolFailure {
        agent: String,
        cwd: String,
        permission_mode: String,
        tool_name: String,
        error: String,
        worktree: Option<WorktreeInfo>,
        agent_id: Option<String>,
        session_id: Option<String>,
    },
    ActivityLog {
        tool_name: String,
        tool_input: Value,
        tool_response: Value,
        /// The session the tool call belongs to. Claude's `PostToolUse`
        /// payloads carry it; routing needs it because a continuation's
        /// tool events are the bulk of what a pane-less session emits.
        session_id: Option<String>,
    },
    PermissionDenied {
        agent: String,
        cwd: String,
        permission_mode: String,
        worktree: Option<WorktreeInfo>,
        agent_id: Option<String>,
        session_id: Option<String>,
    },
    CwdChanged {
        cwd: String,
        worktree: Option<WorktreeInfo>,
        agent_id: Option<String>,
        session_id: Option<String>,
    },
    TaskCreated {
        task_id: String,
        task_subject: String,
        session_id: Option<String>,
    },
    TaskCompleted {
        task_id: String,
        task_subject: String,
        session_id: Option<String>,
    },
    TeammateIdle {
        teammate_name: String,
        team_name: String,
        idle_reason: String,
        session_id: Option<String>,
    },
}

impl AgentEvent {
    /// The session the event belongs to, when the agent's payload carries
    /// one. Used by pane resolution (for environment-scrubbed hook processes
    /// lacking `$TMUX_PANE`) and the hook dispatch trace. Exhaustive over
    /// every variant so newly added events cannot silently drop session-id
    /// routing.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::SessionStart { session_id, .. }
            | Self::SessionTitle { session_id, .. }
            | Self::SessionEnd { session_id, .. }
            | Self::UserPromptSubmit { session_id, .. }
            | Self::Notification { session_id, .. }
            | Self::Stop { session_id, .. }
            | Self::StopFailure { session_id, .. }
            | Self::SubagentStart { session_id, .. }
            | Self::SubagentStop { session_id, .. }
            | Self::PermissionDenied { session_id, .. }
            | Self::ToolStart { session_id, .. }
            | Self::ToolFailure { session_id, .. }
            | Self::ActivityLog { session_id, .. }
            | Self::CwdChanged { session_id, .. }
            | Self::TaskCreated { session_id, .. }
            | Self::TaskCompleted { session_id, .. }
            | Self::TeammateIdle { session_id, .. } => session_id.as_deref(),
        }
    }

    /// The subagent/teammate id when the event came from a child context
    /// sharing the parent's `$TMUX_PANE` (Claude Code populates it only
    /// for subagent/teammate hooks; Antigravity uses the child
    /// `conversationId` when it differs from `rootConversationId`).
    /// Exhaustive over every variant so newly added events cannot silently
    /// drop the parent-state gate.
    pub fn agent_id(&self) -> Option<&str> {
        match self {
            Self::SessionStart { agent_id, .. }
            | Self::SessionEnd { agent_id, .. }
            | Self::UserPromptSubmit { agent_id, .. }
            | Self::Notification { agent_id, .. }
            | Self::Stop { agent_id, .. }
            | Self::StopFailure { agent_id, .. }
            | Self::SubagentStart { agent_id, .. }
            | Self::SubagentStop { agent_id, .. }
            | Self::ToolStart { agent_id, .. }
            | Self::ToolFailure { agent_id, .. }
            | Self::PermissionDenied { agent_id, .. }
            | Self::CwdChanged { agent_id, .. } => agent_id.as_deref(),
            Self::SessionTitle { .. }
            | Self::ActivityLog { .. }
            | Self::TaskCreated { .. }
            | Self::TaskCompleted { .. }
            | Self::TeammateIdle { .. } => None,
        }
    }

    /// Project an `AgentEvent` down to its `AgentEventKind` discriminant.
    pub fn kind(&self) -> AgentEventKind {
        match self {
            Self::SessionStart { .. } => AgentEventKind::SessionStart,
            Self::SessionTitle { .. } => AgentEventKind::SessionTitle,
            Self::SessionEnd { .. } => AgentEventKind::SessionEnd,
            Self::UserPromptSubmit { .. } => AgentEventKind::UserPromptSubmit,
            Self::Notification { .. } => AgentEventKind::Notification,
            Self::Stop { .. } => AgentEventKind::Stop,
            Self::StopFailure { .. } => AgentEventKind::StopFailure,
            Self::SubagentStart { .. } => AgentEventKind::SubagentStart,
            Self::SubagentStop { .. } => AgentEventKind::SubagentStop,
            Self::ToolStart { .. } => AgentEventKind::ToolStart,
            Self::ToolFailure { .. } => AgentEventKind::ToolFailure,
            Self::ActivityLog { .. } => AgentEventKind::ActivityLog,
            Self::PermissionDenied { .. } => AgentEventKind::PermissionDenied,
            Self::CwdChanged { .. } => AgentEventKind::CwdChanged,
            Self::TaskCreated { .. } => AgentEventKind::TaskCreated,
            Self::TaskCompleted { .. } => AgentEventKind::TaskCompleted,
            Self::TeammateIdle { .. } => AgentEventKind::TeammateIdle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_info_default_is_none() {
        let event = AgentEvent::SessionStart {
            agent: "claude".into(),
            cwd: "/tmp".into(),
            permission_mode: "default".into(),
            source: String::new(),
            worktree: None,
            agent_id: None,
            session_id: None,
        };
        match event {
            AgentEvent::SessionStart {
                worktree, agent_id, ..
            } => {
                assert!(worktree.is_none());
                assert!(agent_id.is_none());
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn worktree_info_with_values() {
        let wt = WorktreeInfo {
            name: "feat-branch".into(),
            path: "/tmp/wt".into(),
            branch: "feat".into(),
            original_repo_dir: "/home/user/repo".into(),
        };
        let event = AgentEvent::SessionStart {
            agent: "claude".into(),
            cwd: "/tmp/wt".into(),
            permission_mode: "default".into(),
            source: String::new(),
            worktree: Some(wt.clone()),
            agent_id: Some("abc-123".into()),
            session_id: None,
        };
        match event {
            AgentEvent::SessionStart {
                worktree, agent_id, ..
            } => {
                let wt = worktree.unwrap();
                assert_eq!(wt.original_repo_dir, "/home/user/repo");
                assert_eq!(agent_id.unwrap(), "abc-123");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn session_id_accessor_covers_session_end_and_subagent_and_task_events() {
        let cases: &[AgentEvent] = &[
            AgentEvent::SessionEnd {
                end_reason: "exit".into(),
                agent_id: None,
                session_id: Some("s-end".into()),
            },
            AgentEvent::SubagentStart {
                agent_type: "Explore".into(),
                agent_id: Some("sub-1".into()),
                child_session_id: None,
                session_id: Some("s-sub-start".into()),
            },
            AgentEvent::SubagentStop {
                agent_type: "Explore".into(),
                agent_id: Some("sub-1".into()),
                child_session_id: None,
                last_message: String::new(),
                transcript_path: String::new(),
                session_id: Some("s-sub-stop".into()),
            },
            AgentEvent::TaskCreated {
                task_id: "1".into(),
                task_subject: "Work".into(),
                session_id: Some("s-task-created".into()),
            },
            AgentEvent::TaskCompleted {
                task_id: "1".into(),
                task_subject: "Work".into(),
                session_id: Some("s-task-completed".into()),
            },
            AgentEvent::TeammateIdle {
                teammate_name: "rev".into(),
                team_name: "dev".into(),
                idle_reason: String::new(),
                session_id: Some("s-teammate".into()),
            },
        ];
        let expected = [
            Some("s-end"),
            Some("s-sub-start"),
            Some("s-sub-stop"),
            Some("s-task-created"),
            Some("s-task-completed"),
            Some("s-teammate"),
        ];
        for (event, want) in cases.iter().zip(expected) {
            assert_eq!(event.session_id(), want, "event {:?}", event.kind());
        }
    }
}
