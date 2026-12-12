//! brain's own `requests` tests, unchanged (`app/tests/requests.rs`), run against the Laravel front router.
// The included file is edition 2021, which cannot collapse an `if` into a let chain.
#![allow(clippy::collapsible_if)]

#[ctor::ctor]
fn front() {
    socialreins_brain_laravel::install_front();
}

include!("../../app/tests/requests.rs");
