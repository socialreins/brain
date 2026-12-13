//! Request body limits: the default for `/v1` and `/auth`, and the routes that take more.

/// Largest `/v1` and `/auth` request body; a waitlist signup is well under 1 KB.
pub const MAX_BODY_BYTES: usize = 4096;
/// Passkey bodies carry an attestation or assertion, which can run past 4 KiB.
pub const MAX_PASSKEY_BODY_BYTES: usize = 16 * 1024;
/// 50 sign-up domains can pass 4 KiB.
pub const MAX_ADMIN_BODY_BYTES: usize = 16 * 1024;
pub const MAX_AUTOMATION_BODY_BYTES: usize = 32 * 1024;
/// A contact message, or a draft for AI writing help, of 5000 characters can pass 4 KiB.
pub const MAX_CONTACT_BODY_BYTES: usize = 32 * 1024;
/// A post group carries a body and media per platform, a post a thread of up to 26 posts;
/// `/mcp` takes the same.
pub const MAX_GROUP_BODY_BYTES: usize = 64 * 1024;
/// A newsletter body of 20000 characters, each up to 4 bytes and some escaped.
pub const MAX_NEWSLETTER_BODY_BYTES: usize = 128 * 1024;
/// A bulk inbox change names up to 200 items, each a UUID: about 8 KB.
pub const MAX_BULK_BODY_BYTES: usize = 16 * 1024;
/// 2000 contacts with a handle, a name, an email and 20 tags each; the web app caps its CSV at
/// 1 MB, which a JSON array can grow past.
pub const MAX_CONTACTS_BODY_BYTES: usize = 4 * 1024 * 1024;
