//! Golden scenarios (decision 0051 in ArchBoss): the answers of an area's routes, recorded on the
//! code as it was before the area moved and replayed after, so a move cannot change one.
//!
//! A scenario calls routes and passes each answer to [`Golden::record`]: the status and the JSON body,
//! with what changes between runs (ids, times) replaced by stable placeholders, numbered in order of
//! first appearance so two different ids stay two different placeholders. The answers are compared with
//! `tests/golden/<area>.json`. The first commit of an area's PR records the file on the old code
//! (`UPDATE_GOLDEN=1`); the move may not change it.
use std::{collections::HashMap, fs, path::PathBuf};

use regex::Regex;
use serde_json::{Map, Value, json};

pub struct Golden {
    area: &'static str,
    steps: Vec<Value>,
    seen: HashMap<String, usize>,
    uuid: Regex,
    time: Regex,
}

impl Golden {
    pub fn new(area: &'static str) -> Self {
        Self {
            area,
            steps: Vec::new(),
            seen: HashMap::new(),
            uuid: Regex::new(
                "[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}",
            )
            .expect("uuid regex"),
            time: Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})")
                .expect("time regex"),
        }
    }

    fn text(&mut self, s: &str) -> String {
        let s = self.time.replace_all(s, "<time>").into_owned();
        let found: Vec<String> = self
            .uuid
            .find_iter(&s)
            .map(|m| m.as_str().to_owned())
            .collect();
        let mut out = s;
        for id in found {
            let next = self.seen.len() + 1;
            let n = *self.seen.entry(id.to_lowercase()).or_insert(next);
            out = out.replace(&id, &format!("<uuid:{n}>"));
        }
        out
    }

    fn value(&mut self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.text(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.value(x)).collect()),
            Value::Object(o) => {
                // Sorted, so the file does not depend on how the answer was built.
                let mut keys: Vec<&String> = o.keys().collect();
                keys.sort();
                let mut m = Map::new();
                for k in keys {
                    m.insert(self.text(k), self.value(&o[k]));
                }
                Value::Object(m)
            }
            other => other.clone(),
        }
    }

    /// Records one answer under `step`, a short name of what was asked (`"POST /v1/labels, twice"`).
    pub fn record(&mut self, step: &str, status: u16, body: &Value) {
        let body = self.value(body);
        self.steps
            .push(json!({"step": step, "status": status, "body": body}));
    }

    fn file(&self) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden")
            .join(format!("{}.json", self.area))
    }

    /// The recorded steps as the text of the golden file.
    pub fn render(&self) -> String {
        serde_json::to_string_pretty(&self.steps).expect("json") + "\n"
    }

    /// Compares with the committed file, or writes it when `UPDATE_GOLDEN` is set.
    pub fn assert_unchanged(&self) {
        let actual = self.render();
        if std::env::var_os("UPDATE_GOLDEN").is_some() {
            fs::write(self.file(), &actual).expect("write the golden file");
            return;
        }
        let expected = fs::read_to_string(self.file()).unwrap_or_else(|e| {
            panic!(
                "golden file for {} is missing ({e}); record it on the old code with UPDATE_GOLDEN=1",
                self.area
            )
        });
        if expected != actual {
            let wanted: Vec<Value> = serde_json::from_str(&expected).expect("golden json");
            for (i, step) in self.steps.iter().enumerate() {
                assert_eq!(
                    wanted.get(i),
                    Some(step),
                    "{}: step {} ({}) answers differently from the golden file",
                    self.area,
                    i + 1,
                    step["step"]
                );
            }
            assert_eq!(
                wanted.len(),
                self.steps.len(),
                "{}: steps differ",
                self.area
            );
        }
    }
}
