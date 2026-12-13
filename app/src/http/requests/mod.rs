//! What each route accepts and checks, one file per area. A request type is deserialised from the
//! body, then `validate` turns it into the checked values or the 422 to answer.
pub mod contact;
