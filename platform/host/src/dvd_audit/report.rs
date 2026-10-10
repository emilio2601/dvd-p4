//! Bounded diagnostic aggregation. Report rows contain metadata only.
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Write},
};

#[derive(Clone, Default)]
pub(super) struct Location {
    pub block: u64,
    pub lba: u64,
    pub es: Option<u64>,
    pub pts: Option<u64>,
    pub approximate: bool,
}
impl Location {
    pub fn text(&self) -> String {
        format!(
            "block={} lba={} es={:?} pts={:?} approximate={}",
            self.block, self.lba, self.es, self.pts, self.approximate
        )
    }
}
#[derive(Default)]
struct Bucket {
    count: u64,
    examples: Vec<String>,
}
#[derive(Default)]
pub(super) struct Counts {
    entries: BTreeMap<(String, String), Bucket>,
    overflow: u64,
}
impl Counts {
    pub fn add(&mut self, kind: &str, code: impl Into<String>, location: &str) {
        let key = (kind.to_owned(), code.into());
        if self.entries.len() >= 4096 && !self.entries.contains_key(&key) {
            self.overflow += 1;
            return;
        }
        let bucket = self.entries.entry(key).or_default();
        bucket.count += 1;
        if bucket.examples.len() < 4 && !bucket.examples.iter().any(|v| v == location) {
            bucket.examples.push(location.to_owned());
        }
    }
    pub fn feature(&mut self, code: impl Into<String>, location: &str) {
        self.add("feature", code, location);
    }
    pub fn finding(&mut self, code: impl Into<String>, location: &str) {
        self.add("finding", code, location);
    }
    pub fn write(&self, output: &mut File, scope: &str) -> io::Result<()> {
        for ((kind, code), bucket) in &self.entries {
            row(
                output,
                kind,
                scope,
                code,
                bucket.count,
                &bucket.examples.join("; "),
            )?;
        }
        if self.overflow != 0 {
            row(
                output,
                "limit",
                scope,
                "group_overflow",
                self.overflow,
                "additional groups omitted",
            )?;
        }
        Ok(())
    }
}
pub(super) fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}
pub(super) fn row(
    output: &mut File,
    kind: &str,
    scope: &str,
    code: &str,
    count: u64,
    detail: &str,
) -> io::Result<()> {
    writeln!(
        output,
        "{}\t{}\t{}\t{}\t{}",
        escape(kind),
        escape(scope),
        escape(code),
        count,
        escape(detail)
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diagnostic_group_overflow_is_counted_without_unbounded_growth() {
        let mut counts = Counts::default();
        for number in 0..5000 {
            counts.finding(format!("case_{number}"), "synthetic");
        }
        assert_eq!(counts.entries.len(), 4096);
        assert_eq!(counts.overflow, 904);
        counts.finding("case_0", "again");
        assert_eq!(
            counts.entries[&("finding".to_owned(), "case_0".to_owned())].count,
            2
        );
    }
    #[test]
    fn diagnostic_rows_cannot_inject_records_and_examples_are_bounded() {
        assert_eq!(escape("a\tb\nc\\d"), "a\\tb\\nc\\\\d");
        let mut counts = Counts::default();
        for n in 0..100 {
            counts.finding("packet", &n.to_string());
        }
        let bucket = counts.entries.values().next().unwrap();
        assert_eq!(bucket.count, 100);
        assert_eq!(bucket.examples.len(), 4);
    }
}
