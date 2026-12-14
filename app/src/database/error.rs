use std::fmt;

/// Why a statement or a read of its rows failed.
#[derive(Debug, Clone)]
pub enum DbErr {
    /// Brain's own reason, or a failure that only has text.
    Custom(String),
    /// A row that had to be there was not.
    RecordNotFound(String),
    /// A write that had to make a row made none.
    RecordNotInserted,
    /// The database or the driver refused.
    Query(laravel::Error),
}

/// What a constraint of the database said no to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlErr {
    UniqueConstraintViolation(String),
    ForeignKeyConstraintViolation(String),
}

impl DbErr {
    /// The constraint that refused a write, when one did.
    pub fn sql_err(&self) -> Option<SqlErr> {
        let Self::Query(e) = self else {
            return None;
        };
        if laravel::db::is_unique_violation(e) {
            Some(SqlErr::UniqueConstraintViolation(e.to_string()))
        } else if laravel::db::is_foreign_key_violation(e) {
            Some(SqlErr::ForeignKeyConstraintViolation(e.to_string()))
        } else {
            None
        }
    }
}

impl fmt::Display for DbErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Custom(why) => f.write_str(why),
            Self::RecordNotFound(what) => write!(f, "Record not found: {what}"),
            Self::RecordNotInserted => f.write_str("None of the records are inserted"),
            Self::Query(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for DbErr {}

impl From<laravel::Error> for DbErr {
    fn from(e: laravel::Error) -> Self {
        Self::Query(e)
    }
}
