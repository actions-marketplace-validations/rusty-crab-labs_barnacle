//! Coverage parsers for LCOV, `cargo llvm-cov --json`, and Cobertura XML.

use std::collections::{BTreeMap, BTreeSet};

use roxmltree::{Document, Node, ParsingOptions};
use serde::Deserialize;

use crate::model::{CoverageFormat, CoverageReport, CoverageSummary, FileCoverage};
use crate::{Error, Result};

type BranchKey = (u64, String, String);

pub fn parse_lcov(input: &str) -> Result<CoverageReport> {
    let mut files: BTreeMap<String, LcovAcc> = BTreeMap::new();
    let mut current_path: Option<String> = None;
    let mut saw_sf = false;

    for raw in input.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line == "end_of_record" {
            current_path = None;
            continue;
        }
        let Some((tag, rest)) = line.split_once(':') else {
            continue;
        };
        match tag {
            "SF" => {
                saw_sf = true;
                let path = normalize_path(rest.trim());
                files.entry(path.clone()).or_default();
                current_path = Some(path);
            }
            "DA" => {
                let Some(path) = current_path.as_ref() else {
                    continue;
                };
                let mut parts = rest.split(',');
                let (Some(line_no), Some(hits)) = (
                    parts.next().and_then(|s| s.trim().parse::<u64>().ok()),
                    parts.next().and_then(|s| s.trim().parse::<u64>().ok()),
                ) else {
                    continue;
                };
                let acc = files.entry(path.clone()).or_default();
                let entry = acc.lines.entry(line_no).or_insert(0);
                *entry = (*entry).saturating_add(hits);
            }
            "BRDA" => {
                let Some(path) = current_path.as_ref() else {
                    continue;
                };
                let mut parts = rest.splitn(4, ',');
                let (Some(line_no), Some(block), Some(branch), Some(taken)) = (
                    parts.next().and_then(|s| s.trim().parse::<u64>().ok()),
                    parts.next().map(str::trim),
                    parts.next().map(str::trim),
                    parts.next().map(str::trim),
                ) else {
                    continue;
                };
                let hits = if taken == "-" {
                    0
                } else {
                    taken.parse::<u64>().unwrap_or(0)
                };
                let acc = files.entry(path.clone()).or_default();
                let entry = acc
                    .branches
                    .entry((line_no, block.to_owned(), branch.to_owned()))
                    .or_insert(0);
                *entry = (*entry).saturating_add(hits);
            }
            "LF" => {
                if let (Some(path), Ok(n)) = (current_path.as_ref(), rest.trim().parse::<u64>()) {
                    let acc = files.entry(path.clone()).or_default();
                    acc.lf = acc.lf.max(n);
                }
            }
            "LH" => {
                if let (Some(path), Ok(n)) = (current_path.as_ref(), rest.trim().parse::<u64>()) {
                    let acc = files.entry(path.clone()).or_default();
                    acc.lh = acc.lh.max(n);
                }
            }
            "BRF" => {
                if let (Some(path), Ok(n)) = (current_path.as_ref(), rest.trim().parse::<u64>()) {
                    let acc = files.entry(path.clone()).or_default();
                    acc.brf = acc.brf.max(n);
                }
            }
            "BRH" => {
                if let (Some(path), Ok(n)) = (current_path.as_ref(), rest.trim().parse::<u64>()) {
                    let acc = files.entry(path.clone()).or_default();
                    acc.brh = acc.brh.max(n);
                }
            }
            _ => {}
        }
    }

    if !saw_sf {
        return Err(Error::format("no LCOV SF records found"));
    }

    let files = files
        .into_iter()
        .map(|(path, acc)| acc.into_file(path))
        .collect();
    Ok(CoverageReport {
        format: CoverageFormat::Lcov,
        files,
    })
}

#[derive(Default)]
struct LcovAcc {
    lines: BTreeMap<u64, u64>,
    branches: BTreeMap<BranchKey, u64>,
    lf: u64,
    lh: u64,
    brf: u64,
    brh: u64,
}

impl LcovAcc {
    fn into_file(self, path: String) -> FileCoverage {
        let (lines_covered, lines_total) = if self.lines.is_empty() {
            (self.lh.min(self.lf), self.lf)
        } else {
            let covered = self.lines.values().filter(|&&h| h > 0).count() as u64;
            (covered, self.lines.len() as u64)
        };
        let (branches_covered, branches_total) = if self.branches.is_empty() {
            (self.brh.min(self.brf), self.brf)
        } else {
            let covered = self.branches.values().filter(|&&h| h > 0).count() as u64;
            (covered, self.branches.len() as u64)
        };
        FileCoverage {
            path,
            lines_covered,
            lines_total,
            branches_covered,
            branches_total,
        }
    }
}

#[derive(Deserialize)]
struct LlvmExport {
    #[serde(rename = "type", default)]
    kind: String,
    data: Vec<LlvmData>,
}

#[derive(Deserialize)]
struct LlvmData {
    #[serde(default)]
    files: Vec<LlvmFile>,
    #[serde(default)]
    totals: Option<LlvmSummary>,
}

#[derive(Deserialize)]
struct LlvmFile {
    filename: String,
    summary: LlvmSummary,
}

#[derive(Deserialize, Default)]
struct LlvmSummary {
    #[serde(default)]
    lines: LlvmCounts,
    #[serde(default)]
    branches: LlvmCounts,
}

#[derive(Deserialize, Default)]
struct LlvmCounts {
    #[serde(default)]
    count: u64,
    #[serde(default)]
    covered: u64,
}

pub fn parse_llvm_cov_json(input: &str) -> Result<CoverageReport> {
    let export: LlvmExport = serde_json::from_str(input)?;
    if !export.kind.is_empty() && export.kind != "llvm.coverage.json.export" {
        return Err(Error::format(format!(
            "unexpected llvm-cov export type {:?}",
            export.kind
        )));
    }
    if export.data.is_empty() {
        return Err(Error::format("llvm-cov JSON has empty data array"));
    }

    let mut by_path: BTreeMap<String, FileCoverage> = BTreeMap::new();
    let mut fallback_totals: Option<FileCoverage> = None;

    for unit in export.data {
        for file in unit.files {
            let path = normalize_path(&file.filename);
            let incoming = FileCoverage {
                path: path.clone(),
                lines_covered: file.summary.lines.covered.min(file.summary.lines.count),
                lines_total: file.summary.lines.count,
                branches_covered: file
                    .summary
                    .branches
                    .covered
                    .min(file.summary.branches.count),
                branches_total: file.summary.branches.count,
            };
            merge_file(&mut by_path, incoming);
        }
        // `--summary-only` omits `files` and emits only `totals`.
        if let Some(totals) = unit.totals {
            let entry = fallback_totals.get_or_insert_with(|| FileCoverage {
                path: "<totals>".to_owned(),
                ..FileCoverage::default()
            });
            entry.lines_covered += totals.lines.covered.min(totals.lines.count);
            entry.lines_total += totals.lines.count;
            entry.branches_covered += totals.branches.covered.min(totals.branches.count);
            entry.branches_total += totals.branches.count;
        }
    }

    let files = if !by_path.is_empty() {
        by_path.into_values().collect()
    } else if let Some(totals) = fallback_totals {
        vec![totals]
    } else {
        Vec::new()
    };

    Ok(CoverageReport {
        format: CoverageFormat::LlvmCovJson,
        files,
    })
}

pub fn parse_cobertura(input: &str) -> Result<CoverageReport> {
    let options = ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    };
    let doc = Document::parse_with_options(input, options)?;
    let root = doc.root_element();
    if root.tag_name().name() != "coverage" {
        return Err(Error::format(format!(
            "expected <coverage> root element, found <{}>",
            root.tag_name().name()
        )));
    }

    // Multiple <class> elements often point at the same source file (one per
    // Python/Java class), so deduplicate lines by `(filename, line_number)`.
    let mut by_file: BTreeMap<String, CoberturaAcc> = BTreeMap::new();
    for class_node in root
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "class")
    {
        let filename = class_node
            .attribute("filename")
            .or_else(|| class_node.attribute("name"))
            .unwrap_or("<unknown>");
        let path = normalize_path(filename);
        let acc = by_file.entry(path).or_default();

        for lines_container in class_node
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "lines")
        {
            collect_cobertura_lines(lines_container, acc);
        }
    }

    let files = if !by_file.is_empty() {
        by_file
            .into_iter()
            .map(|(path, acc)| acc.into_file(path))
            .collect()
    } else if let (Some(lv), Some(lc)) = (
        attr_u64(root, "lines-valid"),
        attr_u64(root, "lines-covered"),
    ) {
        let bv = attr_u64(root, "branches-valid").unwrap_or(0);
        let bc = attr_u64(root, "branches-covered").unwrap_or(0);
        vec![FileCoverage {
            path: "<totals>".to_owned(),
            lines_covered: lc.min(lv),
            lines_total: lv,
            branches_covered: bc.min(bv),
            branches_total: bv,
        }]
    } else {
        Vec::new()
    };

    Ok(CoverageReport {
        format: CoverageFormat::Cobertura,
        files,
    })
}

#[derive(Default)]
struct CoberturaAcc {
    lines: BTreeMap<u64, u64>,
    branches: BTreeMap<u64, (u64, u64)>,
}

impl CoberturaAcc {
    fn into_file(self, path: String) -> FileCoverage {
        let lines_covered = self.lines.values().filter(|&&h| h > 0).count() as u64;
        let lines_total = self.lines.len() as u64;
        let (branches_covered, branches_total) = self
            .branches
            .values()
            .fold((0u64, 0u64), |(cov, tot), &(c, t)| (cov + c, tot + t));
        FileCoverage {
            path,
            lines_covered,
            lines_total,
            branches_covered,
            branches_total,
        }
    }
}

fn collect_cobertura_lines(container: Node, acc: &mut CoberturaAcc) {
    for line in container
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "line")
    {
        let Some(number) = attr_u64(line, "number") else {
            continue;
        };
        let hits = attr_u64(line, "hits").unwrap_or(0);
        let entry = acc.lines.entry(number).or_insert(0);
        *entry = (*entry).saturating_add(hits);

        if line.attribute("branch") == Some("true")
            && let Some(cond) = line.attribute("condition-coverage")
            && let Some((covered, total)) = parse_condition_coverage(cond)
        {
            let branch = acc.branches.entry(number).or_insert((0, 0));
            branch.0 = branch.0.max(covered.min(total));
            branch.1 = branch.1.max(total);
        }
    }
}

/// Parses `"50% (1/2)"` -> `Some((1, 2))`.
fn parse_condition_coverage(value: &str) -> Option<(u64, u64)> {
    let (_, inner) = value.split_once('(')?;
    let (inner, _) = inner.split_once(')')?;
    let (covered, total) = inner.split_once('/')?;
    Some((covered.trim().parse().ok()?, total.trim().parse().ok()?))
}

fn attr_u64(node: Node, name: &str) -> Option<u64> {
    node.attribute(name)?.trim().parse().ok()
}

fn normalize_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    normalized
        .strip_prefix("./")
        .unwrap_or(&normalized)
        .to_owned()
}

fn merge_file(map: &mut BTreeMap<String, FileCoverage>, incoming: FileCoverage) {
    match map.get_mut(&incoming.path) {
        Some(existing) => {
            existing.lines_total = existing.lines_total.max(incoming.lines_total);
            existing.lines_covered = existing
                .lines_covered
                .max(incoming.lines_covered)
                .min(existing.lines_total);
            existing.branches_total = existing.branches_total.max(incoming.branches_total);
            existing.branches_covered = existing
                .branches_covered
                .max(incoming.branches_covered)
                .min(existing.branches_total);
        }
        None => {
            map.insert(incoming.path.clone(), incoming);
        }
    }
}

pub fn summarize(reports: &[CoverageReport]) -> CoverageSummary {
    let mut formats = BTreeSet::new();
    let mut by_path: BTreeMap<String, FileCoverage> = BTreeMap::new();
    let mut synthetic: Vec<FileCoverage> = Vec::new();

    for report in reports {
        formats.insert(report.format);
        for file in &report.files {
            if file.path == "<totals>" {
                synthetic.push(file.clone());
            } else {
                merge_file(&mut by_path, file.clone());
            }
        }
    }

    let mut summary = CoverageSummary {
        formats: formats.into_iter().collect(),
        ..CoverageSummary::default()
    };
    for file in by_path.values().chain(synthetic.iter()) {
        if file.path != "<totals>" {
            summary.files += 1;
        }
        summary.lines_covered += file.lines_covered;
        summary.lines_total += file.lines_total;
        summary.branches_covered += file.branches_covered;
        summary.branches_total += file.branches_total;
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lcov_da_and_brda_with_duplicate_sf() {
        let lcov = "\
TN:
SF:./src/lib.rs
DA:1,1
DA:2,0
DA:3,2
BRDA:3,0,0,1
BRDA:3,0,1,-
LF:3
LH:2
end_of_record
SF:src/lib.rs
DA:2,1
end_of_record
SF:src/other.rs
LF:10
LH:8
BRF:4
BRH:3
end_of_record
";
        let report = parse_lcov(lcov).unwrap();
        assert_eq!(report.format, CoverageFormat::Lcov);
        assert_eq!(report.files.len(), 2);
        let summary = summarize(&[report]);
        assert_eq!(summary.files, 2);
        assert_eq!((summary.lines_covered, summary.lines_total), (11, 13));
        assert_eq!((summary.branches_covered, summary.branches_total), (4, 6));
    }

    #[test]
    fn parses_llvm_cov_json_files_and_summary_only() {
        let full = r#"{
          "type": "llvm.coverage.json.export",
          "version": "2.0.1",
          "data": [{
            "files": [
              {
                "filename": "/repo/crates/a/src/lib.rs",
                "summary": {
                  "lines": { "count": 40, "covered": 36 },
                  "branches": { "count": 10, "covered": 8 }
                }
              },
              {
                "filename": "/repo/crates/b/src/lib.rs",
                "summary": {
                  "lines": { "count": 60, "covered": 54 },
                  "branches": { "count": 0, "covered": 0 }
                }
              }
            ],
            "totals": { "lines": { "count": 100, "covered": 90 } }
          }]
        }"#;
        let report = parse_llvm_cov_json(full).unwrap();
        let s = summarize(&[report]);
        assert_eq!(s.files, 2);
        assert_eq!((s.lines_covered, s.lines_total), (90, 100));
        assert_eq!((s.branches_covered, s.branches_total), (8, 10));

        let summary_only = r#"{
          "type": "llvm.coverage.json.export",
          "data": [{
            "totals": {
              "lines": { "count": 50, "covered": 45 },
              "branches": { "count": 4, "covered": 2 }
            }
          }]
        }"#;
        let report2 = parse_llvm_cov_json(summary_only).unwrap();
        let s2 = summarize(&[report2]);
        assert_eq!((s2.lines_covered, s2.lines_total), (45, 50));
        assert_eq!((s2.branches_covered, s2.branches_total), (2, 4));
    }

    #[test]
    fn parses_cobertura_and_deduplicates_classes_per_file() {
        let xml = r#"<?xml version="1.0" ?>
<!DOCTYPE coverage SYSTEM "http://cobertura.sourceforge.net/xml/coverage-04.dtd">
<coverage lines-valid="4" lines-covered="3" version="7.0">
  <packages>
    <package name="pkg">
      <classes>
        <class name="Foo" filename="pkg/mod.py">
          <lines>
            <line number="1" hits="1"/>
            <line number="2" hits="0" branch="true" condition-coverage="50% (1/2)"/>
          </lines>
        </class>
        <class name="Bar" filename="pkg/mod.py">
          <lines>
            <line number="1" hits="1"/>
            <line number="3" hits="4"/>
          </lines>
        </class>
      </classes>
    </package>
  </packages>
</coverage>"#;
        let report = parse_cobertura(xml).unwrap();
        let s = summarize(&[report]);
        assert_eq!(s.files, 1);
        assert_eq!((s.lines_covered, s.lines_total), (2, 3));
        assert_eq!((s.branches_covered, s.branches_total), (1, 2));
    }

    #[test]
    fn rejects_invalid_coverage_inputs() {
        assert!(parse_lcov("just some text").is_err());
        assert!(parse_cobertura("<testsuite/>").is_err());
        assert!(parse_llvm_cov_json(r#"{"type":"other","data":[]}"#).is_err());
    }
}
