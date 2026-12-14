//! src/interface/log_fields.rs turns errors into fixed, secret-free log fields. A log line
//! carries these codes, never an error's text: library messages can quote paths, SQL,
//! Garmin responses or credentials.

/// A short code for what kind of error this is: the SQLite result code, the I/O error kind,
/// or `other`. Codes are ASCII words such as `sqlite_database_busy` or `io_permission_denied`.
pub(super) fn error_kind(error: &anyhow::Error) -> String {
    kind(error.chain()).unwrap_or_else(|| "other".into())
}

/// `error_kind` for a typed error and its sources; `fallback` when no cause is recognized.
pub(super) fn source_kind(error: &(dyn std::error::Error + 'static), fallback: &str) -> String {
    kind(std::iter::successors(Some(error), |e| e.source())).unwrap_or_else(|| fallback.into())
}

fn kind<'a>(chain: impl Iterator<Item = &'a (dyn std::error::Error + 'static)>) -> Option<String> {
    for cause in chain {
        if let Some(sqlite) = cause.downcast_ref::<rusqlite::Error>() {
            return match sqlite {
                rusqlite::Error::SqliteFailure(failure, _) => {
                    Some(format!("sqlite_{}", snake(&format!("{:?}", failure.code))))
                }
                _ => Some("sqlite".into()),
            };
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            return Some(format!("io_{}", snake(&format!("{:?}", io.kind()))));
        }
    }
    None
}

/// Whether the error came from local storage (SQLite or the filesystem).
pub(super) fn is_storage(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.is::<rusqlite::Error>() || cause.is::<std::io::Error>())
}

/// Milliseconds since `started`, saturating.
pub(super) fn elapsed_ms(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// `DatabaseBusy` → `database_busy`; anything but ASCII letters and digits is dropped.
fn snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for c in name.chars().filter(char::is_ascii_alphanumeric) {
        if c.is_ascii_uppercase() && !out.is_empty() {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{error_kind, is_storage, source_kind};

    #[test]
    fn error_kinds_are_fixed_codes_without_the_error_text() {
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some("database /secret/path is locked".into()),
        );
        let error = anyhow::Error::new(busy).context("reading scheduler state");
        assert_eq!(error_kind(&error), "sqlite_database_busy");
        assert!(is_storage(&error));
        let io = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "/secret/path",
        ));
        assert_eq!(error_kind(&io), "io_permission_denied");
        let boxed: Box<dyn std::error::Error + Send + Sync> =
            Box::new(rusqlite::Error::QueryReturnedNoRows);
        assert_eq!(source_kind(boxed.as_ref(), "storage"), "sqlite");
        let other = anyhow::anyhow!("token fixture-secret refused");
        assert_eq!(error_kind(&other), "other");
        assert!(!is_storage(&other));
    }
}
