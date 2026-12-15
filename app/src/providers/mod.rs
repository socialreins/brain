//! What brain registers in Laravel's service container, one provider per group of services
//! (decision 0051, stage 3). A handler asks for the group it uses (`Inject<Limiters>`) instead of
//! taking the whole `AppState`, which is being emptied group by group.
//!
//! The groups are built once, by `AppState::new` from the configuration, and the container
//! registers those same values, so a test that swaps one on the state swaps it for the container
//! too when it builds the application from that state.
use laravel::container::Registrar;

use crate::config::site::Site;
use crate::services::connectors::Connectors;
use crate::services::limiters::Limiters;
use crate::state::AppState;

/// Every provider of brain's services.
pub fn register(app: &mut Registrar, state: &AppState) {
    site(app, state);
    limiters(app, state);
    connectors(app, state);
    services(app, state);
}

/// The site's addresses, switches and keys.
pub fn site(app: &mut Registrar, state: &AppState) {
    app.instance::<Site>(state.site.clone());
}

/// The rate limiters of the API.
pub fn limiters(app: &mut Registrar, state: &AppState) {
    app.instance::<Limiters>(state.limiters.clone());
}

/// The providers an account can be connected to.
pub fn connectors(app: &mut Registrar, state: &AppState) {
    app.instance::<Connectors>(state.connectors.clone());
}

/// The services the domain code calls: payments, AI steps, mail, settings saved in the admin
/// console, sealing and passkeys, site admins, outgoing webhooks, post media and the feed reader.
pub fn services(app: &mut Registrar, state: &AppState) {
    app.instance(state.stripe.clone());
    app.instance(state.ai.clone());
    app.instance(state.mailer.clone());
    crate::mail::provider(app, &state.mailer);
    app.instance(state.settings.clone());
    app.instance_as(state.cipher.clone());
    app.instance_as(state.webauthn.clone());
    app.instance(state.admins.clone());
    app.instance(state.webhooks.clone());
    app.instance(state.media.clone());
    app.instance(state.feeds.clone());
}
