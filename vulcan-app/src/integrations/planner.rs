//! The shared push planner: the connector-neutral decisions of a push,
//! publication, or selective reconciliation (roadmap 15.6).
//!
//! A connector gathers what it knows about one object (whether the route
//! manages it, whether the projection or the note changed since the last
//! run, whether the remote object is there and holds the projection or
//! changed) and asks [`decide_push`] or [`decide_departure`] what to do.
//! The connector keeps its own transport, preconditions, rendering,
//! capability checks, and report; the planner owns the rules every
//! connector shares: only route-managed objects are written, remote edits
//! are detected before mutation, unchanged projections are skipped,
//! unmanaged objects are preserved, and repeated runs are idempotent.

use super::contract::PlanVerb;

/// What the route recorded about an object it manages, compared with now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Managed {
    /// The projection equals the one last written.
    pub projection_unchanged: bool,
    /// The local note equals the one last written (the mapping is current).
    pub local_unchanged: bool,
}

/// The remote object now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remote {
    /// There is no remote object where the route would write.
    Absent,
    /// There is one.
    Present {
        /// It already holds the projection.
        holds_projection: bool,
        /// It is at the revision the route last recorded (always false for
        /// an object the route does not manage).
        unchanged: bool,
    },
}

/// Why an object is not written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushConflict {
    /// An object the route does not manage is in the way.
    Unmanaged,
    /// The managed object was edited remotely since the last run.
    RemoteEdited,
    /// The managed object was deleted remotely since the last run.
    RemoteDeleted,
}

/// What a push does with one selected object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushDecision {
    /// Nothing to write and the mapping is current.
    Unchanged,
    /// Nothing to write, but the mapping is recorded again (the note's
    /// bytes changed without changing the projection, or an interrupted
    /// run wrote the result without recording it).
    Refresh,
    /// The remote object already holds the projection; the route starts
    /// managing it.
    Adopt,
    /// A new remote object.
    Create,
    /// The managed object is replaced; the write carries its recorded
    /// revision as a precondition.
    Update,
    /// The managed object changed remotely and is replaced, as reviewed.
    Overwrite,
    /// The projection is unchanged but the remote object was edited; nothing
    /// is written and the drift is reported.
    RemoteDrift,
    /// Nothing is written.
    Conflict(PushConflict),
}

impl PushDecision {
    /// The shared verb the decision reports as.
    #[must_use]
    pub const fn verb(self) -> PlanVerb {
        match self {
            Self::Unchanged | Self::Refresh | Self::RemoteDrift => PlanVerb::Unchanged,
            Self::Adopt => PlanVerb::Adopt,
            Self::Create => PlanVerb::Create,
            Self::Update => PlanVerb::Update,
            Self::Overwrite => PlanVerb::Overwrite,
            Self::Conflict(_) => PlanVerb::Conflict,
        }
    }
}

/// Decides what a push does with one selected object. `overwrite` is the
/// reviewed permission to replace remote changes to this object.
#[must_use]
pub fn decide_push(managed: Option<Managed>, remote: Remote, overwrite: bool) -> PushDecision {
    if let Remote::Present {
        holds_projection: true,
        ..
    } = remote
    {
        return match managed {
            None => PushDecision::Adopt,
            Some(Managed {
                projection_unchanged: true,
                local_unchanged: true,
            }) => PushDecision::Unchanged,
            Some(_) => PushDecision::Refresh,
        };
    }
    match (managed, remote) {
        (None, Remote::Absent) => PushDecision::Create,
        (None, Remote::Present { .. }) => PushDecision::Conflict(PushConflict::Unmanaged),
        (
            Some(Managed {
                projection_unchanged: true,
                ..
            }),
            Remote::Present { .. },
        ) => PushDecision::RemoteDrift,
        (
            Some(_),
            Remote::Present {
                unchanged: true, ..
            },
        ) => PushDecision::Update,
        (Some(_), _) if overwrite => PushDecision::Overwrite,
        (Some(_), Remote::Absent) => PushDecision::Conflict(PushConflict::RemoteDeleted),
        (Some(_), Remote::Present { .. }) => PushDecision::Conflict(PushConflict::RemoteEdited),
    }
}

/// A managed remote object whose note left the selection, now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Departed {
    /// It is gone remotely.
    Absent,
    /// It is at the revision the route last recorded.
    Unchanged,
    /// It was edited remotely since the last run.
    Edited,
}

/// What a push does with a managed object whose note left the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepartureDecision {
    /// It is gone already; the mapping is dropped silently.
    Forget,
    /// It moves to the route's archive.
    Archive,
    /// It stays and is forgotten.
    Retain,
    /// It was edited remotely; nothing is archived.
    Conflict,
}

impl DepartureDecision {
    /// The shared verb the decision reports as, if it is reported.
    #[must_use]
    pub const fn verb(self) -> Option<PlanVerb> {
        match self {
            Self::Forget => None,
            Self::Archive => Some(PlanVerb::Archive),
            Self::Retain => Some(PlanVerb::Retain),
            Self::Conflict => Some(PlanVerb::Conflict),
        }
    }
}

/// Decides what a push does with a departed object. `archive` says whether
/// the route archives departed objects; a route that does not leaves them
/// in place, edited or not.
#[must_use]
pub const fn decide_departure(remote: Departed, archive: bool) -> DepartureDecision {
    match (remote, archive) {
        (Departed::Absent, _) => DepartureDecision::Forget,
        (Departed::Unchanged, true) => DepartureDecision::Archive,
        (Departed::Edited, true) => DepartureDecision::Conflict,
        (_, false) => DepartureDecision::Retain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn managed(projection_unchanged: bool, local_unchanged: bool) -> Managed {
        Managed {
            projection_unchanged,
            local_unchanged,
        }
    }

    const HOLDS: Remote = Remote::Present {
        holds_projection: true,
        unchanged: true,
    };
    const AT_RECORD: Remote = Remote::Present {
        holds_projection: false,
        unchanged: true,
    };
    const EDITED: Remote = Remote::Present {
        holds_projection: false,
        unchanged: false,
    };

    #[test]
    fn remote_objects_holding_the_projection_are_never_written() {
        assert_eq!(decide_push(None, HOLDS, false), PushDecision::Adopt);
        assert_eq!(
            decide_push(Some(managed(true, true)), HOLDS, false),
            PushDecision::Unchanged
        );
        assert_eq!(
            decide_push(Some(managed(true, false)), HOLDS, true),
            PushDecision::Refresh
        );
        // An interrupted run wrote the new projection without recording it.
        assert_eq!(
            decide_push(Some(managed(false, false)), HOLDS, false),
            PushDecision::Refresh
        );
    }

    #[test]
    fn unmanaged_objects_are_created_or_preserved() {
        assert_eq!(
            decide_push(None, Remote::Absent, false),
            PushDecision::Create
        );
        for overwrite in [false, true] {
            assert_eq!(
                decide_push(None, EDITED, overwrite),
                PushDecision::Conflict(PushConflict::Unmanaged)
            );
        }
    }

    #[test]
    fn managed_objects_update_unless_changed_remotely() {
        assert_eq!(
            decide_push(Some(managed(false, false)), AT_RECORD, false),
            PushDecision::Update
        );
        assert_eq!(
            decide_push(Some(managed(false, false)), EDITED, false),
            PushDecision::Conflict(PushConflict::RemoteEdited)
        );
        assert_eq!(
            decide_push(Some(managed(false, false)), Remote::Absent, false),
            PushDecision::Conflict(PushConflict::RemoteDeleted)
        );
        assert_eq!(
            decide_push(Some(managed(false, false)), EDITED, true),
            PushDecision::Overwrite
        );
        assert_eq!(
            decide_push(Some(managed(false, false)), Remote::Absent, true),
            PushDecision::Overwrite
        );
        // An unchanged projection never overwrites remote edits.
        assert_eq!(
            decide_push(Some(managed(true, true)), EDITED, true),
            PushDecision::RemoteDrift
        );
        assert_eq!(
            decide_push(Some(managed(true, true)), Remote::Absent, false),
            PushDecision::Conflict(PushConflict::RemoteDeleted)
        );
    }

    #[test]
    fn departed_objects_archive_retain_or_conflict() {
        assert_eq!(
            decide_departure(Departed::Absent, true),
            DepartureDecision::Forget
        );
        assert_eq!(
            decide_departure(Departed::Unchanged, true),
            DepartureDecision::Archive
        );
        assert_eq!(
            decide_departure(Departed::Edited, true),
            DepartureDecision::Conflict
        );
        assert_eq!(
            decide_departure(Departed::Edited, false),
            DepartureDecision::Retain
        );
        assert_eq!(DepartureDecision::Forget.verb(), None);
        assert_eq!(PushDecision::RemoteDrift.verb(), PlanVerb::Unchanged);
    }
}
