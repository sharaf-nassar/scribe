//! Beads board, issue-detail, issue-write and epic-graph payloads.
//!
//! Carried by the Beads variants of [`super::ClientMessage`] and
//! [`super::ServerMessage`]. Re-exported from [`crate::protocol`], so every
//! path through that module keeps working.

use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::ClientMessage;

/// Version of the local workspace Beads-board snapshot payload.
///
/// Detail reads use separate named messages, so adding them does not change
/// the board snapshot schema or require a version bump.
pub const BEADS_BOARD_PROTOCOL_VERSION: u32 = 1;

/// One issue rendered by the workspace Beads board.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BeadsBoardItem {
    pub id: String,
    pub title: String,
    /// Native Beads priority (`0` is highest, `4` is lowest).
    pub priority: u8,
    #[serde(default)]
    pub blocker_ids: Vec<String>,
    #[serde(default)]
    pub parent_epic_name: Option<String>,
    /// Epic id the display name is derived from. This is what decides Flow
    /// eligibility client-side: no parent epic means no graph to open.
    #[serde(default)]
    pub parent_epic_id: Option<String>,
    /// ISO-8601 timestamp from `bd`, kept verbatim; the client derives the A2
    /// relative-age column from it without a date library. Additive and
    /// `#[serde(default)]` so a payload from an older server still
    /// deserializes, with age left blank rather than the read refused.
    #[serde(default)]
    pub updated_at: String,
}

/// A complete, mutually-exclusive five-queue board snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadsBoardSnapshot {
    pub refreshed_at_epoch_ms: u64,
    #[serde(default)]
    pub backlog_total: u32,
    #[serde(default)]
    pub ready_total: u32,
    #[serde(default)]
    pub in_progress_total: u32,
    #[serde(default)]
    pub blocked_total: u32,
    #[serde(default)]
    pub done_total: u32,
    pub backlog: Vec<BeadsBoardItem>,
    pub ready: Vec<BeadsBoardItem>,
    pub in_progress: Vec<BeadsBoardItem>,
    pub blocked: Vec<BeadsBoardItem>,
    pub done: Vec<BeadsBoardItem>,
}

/// Server-owned loading state for one workspace's Beads board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BeadsBoardState {
    /// `bd context` found no Beads project for this workspace.
    NotDetected,
    /// A refresh is running. A previous memory snapshot may already be paintable.
    Loading {
        #[serde(default)]
        cached: Option<BeadsBoardSnapshot>,
    },
    /// Last-good snapshot. `stale` means a refresh is due or failed.
    Ready {
        snapshot: BeadsBoardSnapshot,
        stale: bool,
        #[serde(default)]
        refresh_error: Option<String>,
    },
    /// `bd` could not be invoked and no last-good snapshot exists.
    Unavailable { message: String },
}

/// Queue assigned by the server using the board classifier's precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadsIssueQueue {
    Backlog,
    Ready,
    InProgress,
    Blocked,
    Done,
}

/// Fact that caused the server to assign an issue to its queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadsIssueQueueBasis {
    ClosedStatus,
    BlockedStatus,
    OpenBlockers,
    InProgressStatus,
    ReadySet,
    BacklogFallback,
}

/// One issue related to the detailed issue through a blocking edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadsIssueLink {
    pub id: String,
    pub title: String,
}

/// One newest-first comment in a detailed issue response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadsIssueComment {
    pub author: String,
    /// ISO-8601 timestamp from `bd`, kept verbatim.
    pub created_at: String,
    pub body: String,
}

/// Complete, bounded issue data returned by a detail read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadsIssueDetail {
    pub id: String,
    pub title: String,
    pub description: String,
    pub acceptance_criteria: String,
    pub notes: String,
    pub design: String,
    pub spec_id: Option<String>,
    pub status: String,
    /// Native Beads priority (`0` is highest, `4` is lowest).
    pub priority: u8,
    pub issue_type: String,
    pub labels: Vec<String>,
    /// Parent epic title resolved by the server from the `parent-child` relation.
    #[serde(default)]
    pub parent_epic_name: Option<String>,
    pub assignee: Option<String>,
    pub owner: Option<String>,
    /// ISO-8601 timestamp from `bd`, kept verbatim.
    pub created_at: String,
    /// ISO-8601 timestamp from `bd`, kept verbatim.
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub close_reason: Option<String>,
    pub defer_until: Option<String>,
    pub due_at: Option<String>,
    pub estimated_minutes: Option<u32>,
    pub external_ref: Option<String>,
    pub blockers: Vec<BeadsIssueLink>,
    pub dependents: Vec<BeadsIssueLink>,
    /// Newest 50 comments at most, in newest-first order.
    pub comments: Vec<BeadsIssueComment>,
    /// Older comments omitted from `comments` by the server cap.
    pub hidden_comment_count: u32,
    pub queue: BeadsIssueQueue,
    pub queue_basis: BeadsIssueQueueBasis,
}

/// One server-side `bd` write selected by client chrome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadsIssueWrite {
    SetTitle { title: String },
    SetDescription { description: String },
    SetAcceptance { acceptance: String },
    SetNotes { notes: String },
    SetDesign { design: String },
    SetSpecId { spec_id: Option<String> },
    SetPriority { priority: u8 },
    SetType { issue_type: String },
    SetLabels { labels: Vec<String> },
    SetStatus { status: String, clear_defer: bool },
    Claim,
    CloseIssue,
    UndoClose,
    AddComment { body: String },
}

/// Optional optimistic-concurrency checks captured from a fresh detail read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadsIssueWriteGuards {
    #[serde(default)]
    pub if_status: Option<String>,
    #[serde(default)]
    pub if_assignee: Option<String>,
}

/// Outcome of one typed issue write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadsIssueWriteResult {
    Applied {
        generation: u64,
    },
    PreconditionFailed,
    Failed {
        reason: String,
        /// The server stopped waiting for `bd` and killed it, so the change
        /// may still have landed: the outcome is unknown, not "nothing was
        /// saved". Typed so a client need not read `reason` to tell the two
        /// apart. Additive: left off the wire unless true, and a missing
        /// field means false, so either side may predate it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        timed_out: bool,
    },
}

/// One issue in an epic's dependency graph.
///
/// Deliberately narrower than [`BeadsIssueDetail`]: the Flow view paints a
/// compact node and opens the existing detail panel for everything else, so
/// the graph carries only what a node renders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadsGraphNode {
    pub id: String,
    pub title: String,
    /// Native Beads priority (`0` is highest, `4` is lowest).
    pub priority: u8,
    pub status: String,
    /// Queue assigned by the same classifier the board uses, so a node's state
    /// treatment cannot disagree with the lane the card came from.
    pub queue: BeadsIssueQueue,
    #[serde(default)]
    pub assignee: Option<String>,
    /// ISO-8601 timestamp from `bd`, kept verbatim.
    pub updated_at: String,
}

/// One `blocks` edge between two members of the same epic.
///
/// `parent-child` defines epic membership, not adjacency, so it never appears
/// here. Satisfied (closed-blocker) edges are included: the graph shows what a
/// node waited on, not only what still blocks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadsGraphEdge {
    /// Blocker: the issue that must finish first.
    pub from: String,
    /// Dependent: the issue held up by `from`.
    pub to: String,
}

/// The most nodes one epic graph may carry.
///
/// Both ends share this constant because it is a wire bound, not a local
/// policy: were the server to admit a graph the client refuses, the strip
/// would drop it with nothing but a debug line to explain the blank.
pub const MAX_FLOW_NODES: usize = 200;

/// A complete, admitted epic dependency graph.
///
/// There is deliberately no `truncated` flag. An epic exceeding the server's
/// bound is refused outright ([`BeadsEpicGraphRefusal::TooLarge`]) rather than
/// served partial, so a cursor node can never be cut out of its own graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadsEpicGraph {
    pub epic_id: String,
    pub epic_title: String,
    /// Members already closed, for the band's progress readout.
    pub closed: u32,
    /// Total members, equal to `nodes.len()` — carried explicitly so the band
    /// does not have to re-derive it.
    pub total: u32,
    pub nodes: Vec<BeadsGraphNode>,
    pub edges: Vec<BeadsGraphEdge>,
}

/// Why the server declined to serve a graph for an otherwise valid request.
///
/// The client renders none of these — every refusal means "stay in Lanes" —
/// but the reason is logged server-side so an epic that never opens is
/// diagnosable instead of mysterious.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadsEpicGraphRefusal {
    /// The requested id names no epic, or the epic has no members.
    NoEpic,
    /// The `blocks` edges contain a cycle, so no layered ranking exists.
    Cycle,
    /// A member shares no edge with any other member.
    Disconnected,
    /// A member is blocked by an issue outside the epic.
    ExternalBlocker,
    /// The epic exceeds the node or per-node edge bound.
    TooLarge,
}

/// Correlated reply to [`ClientMessage::RequestBeadsEpicGraph`].
///
/// Typed rather than an `Option` so a refusal carries its reason: the three
/// arms separate an admitted graph, a deliberate refusal, and a failed read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadsEpicGraphOutcome {
    Graph(Box<BeadsEpicGraph>),
    NoGraph { reason: BeadsEpicGraphRefusal },
    Unavailable { message: String },
}
