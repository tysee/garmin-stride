//! src/scheduler/mod.rs is the background-sync boundary: the pure policy deciding what a tick
//! imports and when the next one runs, and the per-profile state the HTTP server's scheduler
//! thread keeps in the profile database (shown, without secrets, in get_capabilities_v1).

mod due;
mod policy;
mod sqlite;

pub use due::{DueSession, check_at, due_without_activity, sport_family};

pub use policy::{
    HealthPlan, Mode, Plan, ProfileState, Settle, extra_tick, local_date, local_instant,
    morning_over, next_run, plan,
};
pub use sqlite::{SchedulerState, SqliteScheduler};
