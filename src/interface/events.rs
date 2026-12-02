//! src/interface/events.rs renders the local event journal for operators: ordered pages,
//! re-queueing a dead or expired webhook delivery, and pruning past the retention window.

use super::output::Output;
use crate::config::Settings;
use crate::events::{EventState, SqliteEvents};
use anyhow::{Result, bail};
use clap::{Subcommand, ValueEnum};
use std::fmt::Write as _;

#[derive(Subcommand)]
pub(super) enum EventCommand {
    /// List events in ascending sequence order after --after (payloads hold no personal values).
    List {
        /// Show events with a larger sequence number; 0 starts at the oldest kept.
        #[arg(long, default_value_t = 0)]
        after: u64,
        /// Page size, 1..=100.
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Only events in this delivery state.
        #[arg(long, value_enum)]
        state: Option<StateFilter>,
    },
    /// Queue a dead or expired event for webhook delivery again, from its first attempt.
    Retry { seq: u64 },
    /// Delete events older than the 30-day retention window now (background ticks also prune).
    Prune,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum StateFilter {
    Pending,
    Delivered,
    Dead,
    Expired,
}
impl From<StateFilter> for EventState {
    fn from(value: StateFilter) -> Self {
        match value {
            StateFilter::Pending => Self::Pending,
            StateFilter::Delivered => Self::Delivered,
            StateFilter::Dead => Self::Dead,
            StateFilter::Expired => Self::Expired,
        }
    }
}

/// Open the profile database (validating its schema) and bind the journal to it.
pub(super) fn journal(settings: &Settings) -> Result<SqliteEvents> {
    super::cli::history(settings)?;
    Ok(SqliteEvents::attach(settings.database.clone()))
}

pub(super) fn run(action: EventCommand, settings: &Settings, output: Output<'_>) -> Result<()> {
    let events = journal(settings)?;
    match action {
        EventCommand::List {
            after,
            limit,
            state,
        } => {
            let page = events.page(after, limit, state.map(Into::into))?;
            let mut text = String::new();
            for event in &page {
                let subject = event
                    .data
                    .garmin_id
                    .as_deref()
                    .or(event.date.as_deref())
                    .or(event.data.kind.as_deref())
                    .unwrap_or("-");
                writeln!(
                    text,
                    "{:>6}  {}  {:<24} {:<12} {} ({} attempts)",
                    event.seq,
                    event.occurred_at,
                    event.kind.as_str(),
                    subject,
                    event.state.as_str(),
                    event.attempts
                )?;
            }
            if page.is_empty() {
                text.push_str("No events after this sequence number.");
            }
            output.message(&super::responses::event_page(&page, limit), text.trim_end())
        }
        EventCommand::Retry { seq } => {
            if !events.retry(seq)? {
                bail!("event {seq} does not exist or was already delivered");
            }
            output.message(
                &serde_json::json!({"seq": seq, "state": "pending"}),
                &format!("Event {seq} is queued for delivery again."),
            )
        }
        EventCommand::Prune => {
            let removed = events.prune(chrono::Utc::now())?;
            output.message(
                &serde_json::json!({"removed": removed, "retention_days": crate::events::RETENTION_DAYS}),
                &format!("Removed {removed} events older than {} days.", crate::events::RETENTION_DAYS),
            )
        }
    }
}
