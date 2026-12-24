//! Per-session mobile input authority. Claims and user input take the session's
//! handoff barrier, then its PTY writer. Forced lifecycle revocation advances the
//! generation without waiting for I/O, preventing stale queued claims or input.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use scribe_common::protocol::TerminalSize;

pub type SharedAuthority = Arc<Mutex<InputAuthority>>;

/// Additional gate only; callers must retain their window/agent policy checks.
/// Recheck after acquiring the PTY write lock to reject queued stale input.
#[must_use]
pub fn permits_legacy(authority: &SharedAuthority) -> bool {
    authority
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .permits(None, Instant::now())
}

/// Reject legacy work queued before any intervening control transition.
#[must_use]
pub fn permits_legacy_at(authority: &SharedAuthority, generation: u64) -> bool {
    let authority = authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    authority.generation() == generation && authority.permits(None, Instant::now())
}

/// As [`permits_legacy_at`], for a decision that must fail closed on a lease
/// that has run out but has not been expired.
///
/// A lease ends in two steps. Its time passes, and then the connection that
/// held it notices and expires it, which is what moves the generation on.
/// Between the two [`permits_legacy_at`] already answers yes with the
/// generation unchanged, so work that was queued while the lease was live
/// goes through as if control had never changed hands. Desktop typing may
/// resume that early. A decision that must not inherit authority across a
/// control change may not: here any lease still on record refuses, live or
/// run out.
#[must_use]
pub fn permits_legacy_unbroken_at(authority: &SharedAuthority, generation: u64) -> bool {
    let authority = authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    authority.generation() == generation && authority.lease.is_none()
}

pub const LEASE_DURATION: Duration = Duration::from_secs(15);

/// Connection IDs are allocated by the authenticated remote admission path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionId(pub u64);

#[derive(Debug, Clone)]
pub struct Lease {
    pub connection: ConnectionId,
    pub epoch: u64,
    pub label: String,
    expires: Instant,
    input_sequence: u64,
}

/// A controller's explicit size for one session, with the desktop size to
/// restore when its control ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeometryOverride {
    pub restore: TerminalSize,
}

/// How long a mobile request waits for a desktop decision before it lapses.
pub const REQUEST_DURATION: Duration = Duration::from_mins(1);

/// At most one request-and-grant petition per session.
#[derive(Debug, Clone)]
pub struct PendingRequest {
    pub connection: ConnectionId,
    pub label: String,
    pub request_id: u64,
    expires: Instant,
    /// Set by the desktop decision; the requester observes it once.
    outcome: Option<bool>,
}

#[derive(Debug, Default)]
pub struct InputAuthority {
    next_epoch: u64,
    lease: Option<Lease>,
    geometry: Option<GeometryOverride>,
    next_request: u64,
    request: Option<PendingRequest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ControlError {
    #[error("input control has expired or was revoked")]
    NotHolder,
    #[error("input control epoch is exhausted")]
    Exhausted,
    #[error("input sequence was already admitted")]
    RepeatedInput,
    #[error("another control request is already pending")]
    Busy,
}

impl InputAuthority {
    /// The caller has already applied the configured claim/grant policy.
    /// Calling again as the live holder renews without changing the epoch.
    pub fn claim(
        &mut self,
        connection: ConnectionId,
        label: String,
        now: Instant,
    ) -> Result<u64, ControlError> {
        if let Some(lease) = self
            .lease
            .as_mut()
            .filter(|lease| lease.connection == connection && lease.expires > now)
        {
            lease.expires = now + LEASE_DURATION;
            return Ok(lease.epoch);
        }
        let epoch = self.next_epoch.checked_add(1).ok_or(ControlError::Exhausted)?;
        self.next_epoch = epoch;
        // A fresh controller starts at the current grid; any pending restore
        // from a predecessor was applied when that predecessor's control ended.
        self.geometry = None;
        self.lease = Some(Lease {
            connection,
            epoch,
            label,
            expires: now + LEASE_DURATION,
            input_sequence: 0,
        });
        Ok(epoch)
    }

    /// Detect lifecycle revocation while an asynchronous claim checks policy.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.next_epoch
    }

    #[must_use]
    pub fn holder(&self, now: Instant) -> Option<&Lease> {
        self.lease.as_ref().filter(|lease| lease.expires > now)
    }

    /// Legacy window/agent input uses None; mobile input must name both its
    /// authenticated connection and the epoch the server granted that connection.
    #[must_use]
    pub fn permits(&self, mobile: Option<(ConnectionId, u64)>, now: Instant) -> bool {
        match (self.holder(now), mobile) {
            (None, None) => true,
            (Some(lease), Some((connection, epoch))) => {
                lease.connection == connection && lease.epoch == epoch
            }
            (None, Some(_)) | (Some(_), None) => false,
        }
    }

    pub fn renew(
        &mut self,
        connection: ConnectionId,
        epoch: u64,
        now: Instant,
    ) -> Result<(), ControlError> {
        if !self.permits(Some((connection, epoch)), now) {
            return Err(ControlError::NotHolder);
        }
        if let Some(lease) = self.lease.as_mut() {
            lease.expires = now + LEASE_DURATION;
        }
        Ok(())
    }

    pub fn release(&mut self, connection: ConnectionId, epoch: u64) -> Result<(), ControlError> {
        if self
            .lease
            .as_ref()
            .is_none_or(|lease| lease.connection != connection || lease.epoch != epoch)
        {
            return Err(ControlError::NotHolder);
        }
        self.revoke();
        Ok(())
    }

    pub fn admit_input(
        &mut self,
        connection: ConnectionId,
        epoch: u64,
        sequence: u64,
        now: Instant,
    ) -> Result<(), ControlError> {
        if !self.permits(Some((connection, epoch)), now) {
            return Err(ControlError::NotHolder);
        }
        let lease = self.lease.as_mut().ok_or(ControlError::NotHolder)?;
        if sequence <= lease.input_sequence {
            return Err(ControlError::RepeatedInput);
        }
        lease.input_sequence = sequence;
        lease.expires = now + LEASE_DURATION;
        Ok(())
    }

    /// Record that the live holder is taking over this session's geometry.
    /// `current` becomes the restore target unless a desktop request follows.
    pub fn begin_geometry_override(
        &mut self,
        connection: ConnectionId,
        epoch: u64,
        current: TerminalSize,
        now: Instant,
    ) -> Result<(), ControlError> {
        if !self.permits(Some((connection, epoch)), now) {
            return Err(ControlError::NotHolder);
        }
        if self.geometry.is_none() {
            self.geometry = Some(GeometryOverride { restore: current });
        }
        Ok(())
    }

    /// A desktop size request during an override only updates the restore
    /// target. Returns whether the request was deferred.
    ///
    /// With no holder the caller applies `size`, which ends an override whose
    /// restore has not been applied yet: a lease can end, or run out, some
    /// time before that happens, and the older size must not follow this one.
    pub fn defer_desktop_resize(&mut self, size: TerminalSize, now: Instant) -> bool {
        if self.holder(now).is_none() {
            self.geometry = None;
            return false;
        }
        match self.geometry.as_mut() {
            Some(geometry) => {
                geometry.restore = size;
                true
            }
            None => false,
        }
    }

    /// Whether [`Self::take_geometry_restore`] has a size to hand back.
    #[must_use]
    pub fn owes_geometry_restore(&self, now: Instant) -> bool {
        self.geometry.is_some() && self.holder(now).is_none()
    }

    /// Once control has ended, hand back the size the desktop should regain.
    pub fn take_geometry_restore(&mut self, now: Instant) -> Option<TerminalSize> {
        if self.holder(now).is_some() {
            return None;
        }
        self.geometry.take().map(|geometry| geometry.restore)
    }

    #[must_use]
    pub fn deadline(&self, connection: ConnectionId) -> Option<Instant> {
        self.lease
            .as_ref()
            .filter(|lease| lease.connection == connection)
            .map(|lease| lease.expires)
    }

    pub fn expire(&mut self, connection: ConnectionId, now: Instant) -> bool {
        if self.deadline(connection).is_some_and(|deadline| deadline <= now) {
            self.revoke();
            true
        } else {
            false
        }
    }

    /// Whether a phone has a claim here that a desktop's exclusive attach must
    /// end with [`Self::revoke`].
    ///
    /// This asks what is on record, not what is live. A lease whose time has
    /// passed keeps its generation until its connection expires it
    /// ([`permits_legacy_unbroken_at`]), and an attach that let it pass would
    /// leave input queued around that lease valid. A petition is ended with
    /// the attach so that its later grant cannot take control from the
    /// desktop that just arrived.
    ///
    /// With neither on record control has not changed hands, and the caller
    /// must leave the generation alone for this reason: moving it drops every
    /// key typed before the client reads the new one.
    #[must_use]
    pub const fn has_claim_on_record(&self) -> bool {
        self.lease.is_some() || self.request.is_some()
    }

    /// Owner reclaim, ownership transfer and close revoke without granting a
    /// different mobile connection any input rights, and cancel any petition
    /// raised against the previous ownership.
    pub fn revoke(&mut self) {
        self.lease = None;
        self.request = None;
        // Exhaustion fails closed in claim, without reusing a prior epoch.
        self.next_epoch = self.next_epoch.saturating_add(1);
    }

    /// Raise a request-and-grant petition. Repeating one's own live request
    /// returns its id; another connection's live request is `Busy`.
    pub fn request(
        &mut self,
        connection: ConnectionId,
        label: String,
        now: Instant,
    ) -> Result<u64, ControlError> {
        if let Some(pending) = self.pending(now) {
            if pending.connection == connection {
                return Ok(pending.request_id);
            }
            return Err(ControlError::Busy);
        }
        let request_id = self.next_request.checked_add(1).ok_or(ControlError::Exhausted)?;
        self.next_request = request_id;
        self.request = Some(PendingRequest {
            connection,
            label,
            request_id,
            expires: now + REQUEST_DURATION,
            outcome: None,
        });
        Ok(request_id)
    }

    /// The live, undecided petition, if any.
    #[must_use]
    pub fn pending(&self, now: Instant) -> Option<&PendingRequest> {
        self.request.as_ref().filter(|pending| pending.outcome.is_none() && pending.expires > now)
    }

    /// The desktop's answer. Accepting grants the requester a lease; the
    /// requester learns either result through [`Self::take_request_outcome`].
    pub fn decide(
        &mut self,
        request_id: u64,
        accept: bool,
        now: Instant,
    ) -> Result<(), ControlError> {
        let pending = self
            .pending(now)
            .filter(|pending| pending.request_id == request_id)
            .cloned()
            .ok_or(ControlError::NotHolder)?;
        if accept {
            self.claim(pending.connection, pending.label.clone(), now)?;
        }
        self.request = Some(PendingRequest { outcome: Some(accept), ..pending });
        Ok(())
    }

    /// A requester observes its decision or lapse once; `None` while pending
    /// or when this connection has no request.
    pub fn take_request_outcome(&mut self, connection: ConnectionId, now: Instant) -> Option<bool> {
        let pending = self.request.as_ref().filter(|pending| pending.connection == connection)?;
        let outcome = pending.outcome.or_else(|| (pending.expires <= now).then_some(false))?;
        self.request = None;
        Some(outcome)
    }

    /// A requester that detached or disconnected withdraws its petition.
    pub fn cancel_request(&mut self, connection: ConnectionId) {
        if self.request.as_ref().is_some_and(|pending| pending.connection == connection) {
            self.request = None;
        }
    }

    pub fn disconnected(&mut self, connection: ConnectionId) {
        if self.lease.as_ref().is_some_and(|lease| lease.connection == connection) {
            self.revoke();
        }
        self.cancel_request(connection);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // @lat: [[test#Test Harness#Mobile Input Authority]]
    #[test]
    fn authority_never_inherits_or_revives_a_stale_lease() {
        let now = Instant::now();
        let phone = ConnectionId(1);
        let tablet = ConnectionId(2);
        let mut gate = InputAuthority::default();
        assert!(gate.permits(None, now));
        assert!(!gate.permits(Some((phone, 1)), now));
        let first = gate.claim(phone, "phone".into(), now).unwrap();
        assert!(!gate.permits(None, now));
        assert!(gate.permits(Some((phone, first)), now));
        gate.admit_input(phone, first, 1, now).unwrap();
        assert_eq!(gate.admit_input(phone, first, 1, now), Err(ControlError::RepeatedInput));
        assert!(!gate.permits(Some((tablet, first)), now));
        assert_eq!(gate.claim(phone, "phone".into(), now).unwrap(), first);
        let next = gate.claim(tablet, "tablet".into(), now).unwrap();
        assert!(next > first);
        gate.disconnected(phone);
        assert!(gate.permits(Some((tablet, next)), now));
        assert_eq!(gate.release(phone, first), Err(ControlError::NotHolder));
        assert_eq!(gate.renew(phone, first, now), Err(ControlError::NotHolder));
        let expired = now + LEASE_DURATION;
        assert!(gate.permits(None, expired));
        assert!(!gate.permits(Some((tablet, next)), expired));
        assert_eq!(gate.renew(tablet, next, expired), Err(ControlError::NotHolder));
        let fresh = gate.claim(tablet, "tablet".into(), expired).unwrap();
        assert!(fresh > next);
        gate.revoke();
        assert!(gate.permits(None, expired));
        assert!(!gate.permits(Some((tablet, fresh)), expired));
        // Request-and-grant: one petition per session, decided once.
        let request = gate.request(phone, "phone".into(), expired).unwrap();
        assert_eq!(gate.request(phone, "phone".into(), expired), Ok(request));
        assert_eq!(gate.request(tablet, "tablet".into(), expired), Err(ControlError::Busy));
        assert_eq!(gate.take_request_outcome(phone, expired), None);
        assert_eq!(gate.decide(request + 1, true, expired), Err(ControlError::NotHolder));
        gate.decide(request, false, expired).unwrap();
        assert!(gate.pending(expired).is_none());
        assert_eq!(gate.take_request_outcome(phone, expired), Some(false));
        assert_eq!(gate.take_request_outcome(phone, expired), None);
        let granted = gate.request(phone, "phone".into(), expired).unwrap();
        gate.decide(granted, true, expired).unwrap();
        assert!(gate.holder(expired).is_some_and(|lease| lease.connection == phone));
        assert_eq!(gate.take_request_outcome(phone, expired), Some(true));
        let lapsed = gate.request(tablet, "tablet".into(), expired).unwrap();
        let later = expired + REQUEST_DURATION;
        assert!(gate.pending(later).is_none());
        assert_eq!(gate.decide(lapsed, true, later), Err(ControlError::NotHolder));
        assert_eq!(gate.take_request_outcome(tablet, later), Some(false));
    }

    /// Between a lease running out and its connection expiring it, a desktop
    /// resize is applied. The size to restore from before it goes with it.
    #[test]
    fn a_desktop_resize_after_a_lease_ran_out_leaves_nothing_to_restore() {
        let size = |cols| TerminalSize { cols, rows: 30, cell_width: 8, cell_height: 16 };
        let now = Instant::now();
        let phone = ConnectionId(1);
        let mut gate = InputAuthority::default();
        let epoch = gate.claim(phone, "phone".into(), now).unwrap();
        gate.begin_geometry_override(phone, epoch, size(80), now).unwrap();
        assert!(gate.defer_desktop_resize(size(100), now), "the phone has the size");

        let ran_out = now + LEASE_DURATION;
        assert!(!gate.defer_desktop_resize(size(120), ran_out), "the desktop has it back");
        assert!(gate.expire(phone, ran_out));
        assert_eq!(gate.take_geometry_restore(ran_out), None);
    }

    /// A lease that has run out is not yet a lease that has been expired:
    /// until its holder's connection expires it the generation stands still.
    /// A decision that must fail closed refuses for the whole of that gap.
    #[test]
    fn a_lease_that_only_ran_out_still_refuses_what_must_fail_closed() {
        let now = Instant::now();
        let phone = ConnectionId(1);
        let authority = SharedAuthority::default();
        let before = authority.lock().unwrap().generation();
        assert!(permits_legacy_unbroken_at(&authority, before));

        // Claimed long enough ago that the lease has run out by now.
        let claimed = now.checked_sub(LEASE_DURATION + Duration::from_secs(1)).unwrap();
        authority.lock().unwrap().claim(phone, "phone".into(), claimed).unwrap();
        let during = authority.lock().unwrap().generation();
        assert!(permits_legacy_at(&authority, during), "desktop typing resumes with the clock");
        assert!(!permits_legacy_unbroken_at(&authority, during), "the lease is still on record");

        // Expiry moves the generation on, which refuses the old one for good.
        assert!(authority.lock().unwrap().expire(phone, now));
        assert!(!permits_legacy_unbroken_at(&authority, during));
        let after = authority.lock().unwrap().generation();
        assert!(permits_legacy_unbroken_at(&authority, after));
    }
}
