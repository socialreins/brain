//! A task that touches the Laravel database helpers or models needs the application context,
//! which a plain `tokio::spawn` loses (the helper panics and the task never ends). The app
//! spawns through `http::task::spawn`, which keeps the context; this keeps it that way.
use std::{fs, path::Path};

/// Files that may call `tokio::spawn` themselves: the scheduler starts at boot with no request
/// to inherit from, the connectors carry their own task-local, and the mail tests serve a mock.
const ALLOWED: [&str; 5] = [
    "src/http/task.rs",
    "src/console/schedule.rs",
    "src/jobs/scheduled/publish.rs",
    "src/mail/tests.rs",
    "src/services/connectors/mod.rs",
];

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).expect("source dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn the_app_spawns_through_the_context_keeping_helper() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let mut found = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if ALLOWED.contains(&rel.as_str()) {
            continue;
        }
        let text = fs::read_to_string(&file).expect("source");
        if text.contains("tokio::spawn(") {
            found.push(rel);
        }
    }
    assert!(
        found.is_empty(),
        "use `crate::http::task::spawn` instead of `tokio::spawn` in: {found:?}"
    );
}
