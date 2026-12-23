//! Per-connection lane for the Beads requests that run the `bd` CLI.
//!
//! The dispatch loop reads a frame, runs its handler to completion, then reads
//! the next, so a handler that waits on `bd` holds every keystroke of the
//! window behind it. These requests run on one worker task per connection
//! instead, and the loop only queues them. One worker, not a task per request,
//! keeps them in send order: two quick writes to one issue, and a detail read
//! sent after a write, both rely on it.

use super::{Arc, ClientDispatchContext, ClientMessage, dispatch_message};
use tokio::sync::mpsc;

/// Requests the lane holds ahead of its worker. A full lane makes the dispatch
/// loop wait for room, which is how every request was served before the lane,
/// so a flood of frames cannot grow the queue without bound.
const CAPACITY: usize = 64;

/// One connection's lane. The worker starts with the first queued request and
/// ends once the lane is dropped and its queue has drained.
///
/// A request still queued when the connection goes away is dispatched like any
/// other: each handler rechecks that its connection owns the window before it
/// touches `bd` or replies, so it is dropped there, not here.
#[derive(Default)]
pub(super) struct Lane {
    queue: Option<mpsc::Sender<ClientMessage>>,
}

/// The requests that wait on `bd`: issue detail runs two reads and a write
/// runs a read and the write, each under its own deadline. The board read is
/// already spawned and the epic graph only reads the cache, so both stay on
/// the loop.
fn waits_on_bd(msg: &ClientMessage) -> bool {
    matches!(
        msg,
        ClientMessage::RequestBeadsIssueDetail { .. } | ClientMessage::BeadsIssueWrite { .. }
    )
}

impl Lane {
    /// Serve one frame for the dispatch loop: queue it when it waits on `bd`,
    /// otherwise run its handler here, on the loop, as before.
    pub(super) async fn dispatch(
        &mut self,
        msg: ClientMessage,
        context: &mut ClientDispatchContext<'_>,
    ) {
        if let Some(msg) = self.accept(msg, context).await {
            dispatch_message(msg, context).await;
        }
    }

    /// Queue `msg` behind this connection's earlier lane requests, or hand it
    /// back for the loop to dispatch itself.
    ///
    /// A remote connection's request is handed back: its handler refuses it
    /// without reaching `bd`, so there is nothing to keep off the loop.
    async fn accept(
        &mut self,
        msg: ClientMessage,
        context: &ClientDispatchContext<'_>,
    ) -> Option<ClientMessage> {
        if context.is_remote || !waits_on_bd(&msg) {
            return Some(msg);
        }
        let queue = self.queue.get_or_insert_with(|| spawn_worker(context));
        // The worker only goes away if a handler panicked; serve inline then.
        queue.send(msg).await.err().map(|unsent| unsent.0)
    }
}

fn spawn_worker(context: &ClientDispatchContext<'_>) -> mpsc::Sender<ClientMessage> {
    let (queue, mut requests) = mpsc::channel(CAPACITY);
    let server = context.server.clone();
    let writer = Arc::clone(context.writer);
    let attached_ids = Arc::clone(context.attached_ids);
    let window_id = context.window_id;
    let is_remote = context.is_remote;
    tokio::spawn(async move {
        while let Some(msg) = requests.recv().await {
            let mut owned = ClientDispatchContext {
                server: &server,
                writer: &writer,
                attached_ids: &attached_ids,
                window_id,
                is_remote,
            };
            // `Box::pin` the large dispatch future so it lives on the heap
            // rather than bloating this spawned task's stack frame.
            Box::pin(dispatch_message(msg, &mut owned)).await;
        }
    });
    queue
}
