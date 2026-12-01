//! src/workouts/coach/calendar.rs places one library workout on a Garmin calendar date and
//! removes one scheduled session. Like a move, each write is user-requested, journaled in
//! `coach_calendar_writes` before Garmin is contacted, sent once, never retried, and confirmed
//! by reading the entry back. Local snapshots are not rewritten; the affected week must be
//! synced again before it is trusted.

use super::{Entry, Scheduler, positive};
use crate::{
    health::Date,
    workouts::{WorkoutError, WorkoutService},
};

/// The two calendar writes besides a move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalendarAction {
    /// Place a library workout on a date; Garmin creates a new calendar entry.
    Schedule,
    /// Remove one existing calendar entry; the workout stays in the library.
    Unschedule,
}
impl CalendarAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::Unschedule => "unschedule",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "schedule" => Some(Self::Schedule),
            "unschedule" => Some(Self::Unschedule),
            _ => None,
        }
    }
}
/// Where one calendar write stands; only `pending` is unresolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalendarWriteState {
    /// Journaled; Garmin's answer is unknown or the read-back did not confirm it.
    Pending,
    /// The read-back confirmed it: the new entry exists, or the removed one is gone.
    Applied,
    /// Garmin refused outright, the entry changed before the write, or it was left unchanged.
    NotApplied,
    /// Garmin does not return the entry: a removal found nothing to remove, or a placement
    /// Garmin acknowledged cannot be read back.
    Missing,
}
impl CalendarWriteState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Applied => "applied",
            Self::NotApplied => "not_applied",
            Self::Missing => "missing",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "applied" => Some(Self::Applied),
            "not_applied" => Some(Self::NotApplied),
            "missing" => Some(Self::Missing),
            _ => None,
        }
    }
}
/// One journaled placement or removal, recorded before Garmin is contacted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarWrite {
    pub id: u64,
    pub action: CalendarAction,
    /// The library workout placed or the workout of the removed entry.
    pub workout_id: u64,
    /// Known for a removal; for a placement only once Garmin returned the new entry.
    pub schedule_id: Option<u64>,
    pub date: Date,
    pub state: CalendarWriteState,
    pub requested_at: String,
    /// The user instruction a model quoted when MCP requested the write.
    pub request: Option<String>,
}

const NO_PENDING_WRITE: WorkoutError =
    WorkoutError::InvalidInput("no unresolved calendar write is journaled with this ID");
const CHANGED: WorkoutError = WorkoutError::InvalidInput(
    "the Garmin calendar entry's date or workout no longer matches the imported week; sync that week and ask again",
);

impl WorkoutService {
    /// Place one library workout on a Garmin calendar date, journaling first. A definite
    /// refusal closes the row; an unknown outcome leaves it `pending` and is never retried.
    pub fn schedule_workout(
        &self,
        scheduler: &dyn Scheduler,
        workout_id: u64,
        date: Date,
        request: Option<&str>,
    ) -> Result<CalendarWrite, WorkoutError> {
        if let Some(text) = request {
            crate::workouts::validate_request(text)?;
        }
        if workout_id == 0 || workout_id > i64::MAX as u64 {
            return Err(WorkoutError::InvalidInput(
                "workout ID must be a positive Garmin identifier",
            ));
        }
        match self.repository.get(workout_id) {
            Ok(_) => {}
            Err(WorkoutError::NotFound) => {
                return Err(if self.repository.find_session(workout_id)?.is_some() {
                    WorkoutError::InvalidInput(
                        "that ID is a Coach schedule ID; schedule takes a library workout ID",
                    )
                } else {
                    WorkoutError::InvalidInput(
                        "workout ID is not in the local library; sync workouts or the Coach week first",
                    )
                });
            }
            Err(error) => return Err(error),
        }
        let mut write = CalendarWrite {
            id: 0,
            action: CalendarAction::Schedule,
            workout_id,
            schedule_id: None,
            date,
            state: CalendarWriteState::Pending,
            requested_at: chrono::Utc::now().to_rfc3339(),
            request: request.map(str::to_owned),
        };
        write.id = self
            .repository
            .begin_calendar_write(&write)
            .map_err(|error| match error {
                WorkoutError::Conflict => WorkoutError::InvalidInput(
                    "this workout has an unresolved placement on that date; reconcile or clear it first",
                ),
                other => other,
            })?;
        let created = match scheduler.schedule(workout_id, date) {
            Ok(entry) => entry,
            Err(error) => return Err(self.refused(&write, error)?),
        };
        write.schedule_id = Some(created.schedule_id);
        self.repository
            .note_calendar_schedule_id(write.id, created.schedule_id)?;
        self.settle_calendar(scheduler, write, true)
    }
    /// Remove one imported session from the Garmin calendar, journaling first. The entry is
    /// re-read and must still match the imported week; the library workout is kept.
    pub fn unschedule_session(
        &self,
        scheduler: &dyn Scheduler,
        schedule_id: u64,
        request: Option<&str>,
    ) -> Result<CalendarWrite, WorkoutError> {
        if let Some(text) = request {
            crate::workouts::validate_request(text)?;
        }
        positive(schedule_id)?;
        let Some(session) = self.repository.find_session(schedule_id)? else {
            return Err(if self.repository.get(schedule_id).is_ok() {
                WorkoutError::InvalidInput(
                    "that ID is a library workout ID; unschedule takes the schedule ID from coach show",
                )
            } else {
                WorkoutError::InvalidInput(
                    "schedule ID is not in any imported Coach window; sync that week first",
                )
            });
        };
        if self.repository.pending_reschedule(schedule_id)?.is_some() {
            return Err(WorkoutError::InvalidInput(
                "this session has an unresolved move; reconcile or clear it first",
            ));
        }
        let mut write = CalendarWrite {
            id: 0,
            action: CalendarAction::Unschedule,
            workout_id: session.workout.id,
            schedule_id: Some(schedule_id),
            date: session.date,
            state: CalendarWriteState::Pending,
            requested_at: chrono::Utc::now().to_rfc3339(),
            request: request.map(str::to_owned),
        };
        write.id = self
            .repository
            .begin_calendar_write(&write)
            .map_err(|error| match error {
                WorkoutError::Conflict => WorkoutError::InvalidInput(
                    "this session has an unresolved removal; reconcile or clear it first",
                ),
                other => other,
            })?;
        let expected = Entry {
            schedule_id,
            date: session.date,
            workout_id: session.workout.id,
        };
        match scheduler.unschedule(expected) {
            Ok(()) => {}
            // Already gone before anything was sent: report the journal row, not an error.
            Err(WorkoutError::NotFound) => {
                self.repository
                    .finish_calendar_write(write.id, CalendarWriteState::Missing)?;
                write.state = CalendarWriteState::Missing;
                return Ok(write);
            }
            Err(error) => return Err(self.refused(&write, error)?),
        }
        self.settle_calendar(scheduler, write, true)
    }
    /// Resolve a pending calendar write by reading its entry back; never writes.
    pub fn reconcile_calendar_write(
        &self,
        scheduler: &dyn Scheduler,
        id: u64,
    ) -> Result<CalendarWrite, WorkoutError> {
        let pending = self.pending_calendar_write(id)?;
        if pending.schedule_id.is_none() {
            return Err(WorkoutError::InvalidInput(
                "Garmin's schedule ID for this placement is unknown; check the calendar in Garmin Connect, then clear it",
            ));
        }
        self.settle_calendar(scheduler, pending, false)
    }
    /// Close a pending calendar write after the user checked the Garmin calendar themselves.
    pub fn clear_calendar_write(&self, id: u64) -> Result<(), WorkoutError> {
        self.pending_calendar_write(id)?;
        self.repository
            .finish_calendar_write(id, CalendarWriteState::NotApplied)
    }
    /// Journaled placements and removals dated inside a window, newest first.
    pub fn coach_calendar_writes(
        &self,
        window: super::Window,
    ) -> Result<Vec<CalendarWrite>, WorkoutError> {
        self.repository.calendar_writes(window)
    }
    /// One journaled calendar write by its journal ID.
    pub fn calendar_write(&self, id: u64) -> Result<CalendarWrite, WorkoutError> {
        if id == 0 || id > i64::MAX as u64 {
            return Err(WorkoutError::InvalidInput(
                "calendar write ID must be a positive journal identifier",
            ));
        }
        self.repository
            .calendar_write(id)?
            .ok_or(WorkoutError::NotFound)
    }
    fn pending_calendar_write(&self, id: u64) -> Result<CalendarWrite, WorkoutError> {
        let write = self.calendar_write(id).map_err(|error| match error {
            WorkoutError::NotFound => NO_PENDING_WRITE,
            other => other,
        })?;
        if write.state != CalendarWriteState::Pending {
            return Err(NO_PENDING_WRITE);
        }
        Ok(write)
    }
    /// Close the row for a definite answer that changed nothing; anything else may have
    /// reached Garmin and stays pending.
    fn refused(
        &self,
        write: &CalendarWrite,
        error: WorkoutError,
    ) -> Result<WorkoutError, WorkoutError> {
        let (state, error) = match error {
            WorkoutError::Rejected(_) => (CalendarWriteState::NotApplied, error),
            WorkoutError::Conflict => (CalendarWriteState::NotApplied, CHANGED),
            // Garmin does not know the workout (a removal handles a missing entry itself).
            WorkoutError::NotFound => (CalendarWriteState::NotApplied, error),
            _ => return Ok(WorkoutError::Uncertain),
        };
        self.repository.finish_calendar_write(write.id, state)?;
        Ok(error)
    }
    /// Compare the remote entry with the journaled write and record what Garmin shows. Right
    /// after an accepted removal a still-present entry is not proof of refusal.
    fn settle_calendar(
        &self,
        scheduler: &dyn Scheduler,
        mut write: CalendarWrite,
        write_accepted: bool,
    ) -> Result<CalendarWrite, WorkoutError> {
        let schedule_id = write.schedule_id.ok_or(WorkoutError::Uncertain)?;
        let read = scheduler.entry(schedule_id);
        let state = match (write.action, read) {
            (CalendarAction::Schedule, Ok(entry))
                if entry.date == write.date && entry.workout_id == write.workout_id =>
            {
                CalendarWriteState::Applied
            }
            (CalendarAction::Schedule, Err(WorkoutError::NotFound)) => CalendarWriteState::Missing,
            (CalendarAction::Unschedule, Err(WorkoutError::NotFound)) => {
                CalendarWriteState::Applied
            }
            (CalendarAction::Unschedule, Ok(entry))
                if !write_accepted
                    && entry.date == write.date
                    && entry.workout_id == write.workout_id =>
            {
                CalendarWriteState::NotApplied
            }
            _ => return Err(WorkoutError::Uncertain),
        };
        self.repository.finish_calendar_write(write.id, state)?;
        write.state = state;
        Ok(write)
    }
}
