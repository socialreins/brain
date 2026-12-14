//! Jobs: work a round of the scheduler (`console::kernel`) or a request hands to the
//! background, one module a job.
pub mod expiry;
pub mod meta_avatars;
pub mod purges;
pub mod reply_jobs;
pub mod scheduled;
pub mod unknown_outcome;
pub mod x_credit_sweep;
