//! The framework's mail configuration: one mailer, `brain`, whose transport is `mail::Mailer`
//! (Resend, SMTP or the log, chosen from the environment and the admin console's mail settings).
//! The sender address is the transport's own, so the framework's default is a placeholder.
use laravel::config::mail::{Mail, MailerConfig};
use laravel::config::{self, Env};
use laravel::mail::Address;

use crate::mail::DRIVER;

#[config::section]
fn mail(env: &Env) -> Mail {
    let mut mail = Mail::from_env(env);
    mail.add_mailer(DRIVER, MailerConfig::custom(DRIVER));
    mail.default = DRIVER.to_owned();
    mail.from = Address::new("mail@example.com");
    mail
}
