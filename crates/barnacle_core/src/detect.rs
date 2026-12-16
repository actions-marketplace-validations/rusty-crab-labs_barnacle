//! Format auto-detection for test and coverage inputs so callers can pass
//! `--tests` and `--coverage` globs without specifying a format flag.

use crate::Result;
use crate::model::{CoverageReport, TestCase};
use crate::{cargo_test, coverage, junit};

pub fn parse_tests(input: &str) -> Result<Vec<TestCase>> {
    let trimmed = strip_bom(input).trim_start();
    if trimmed.starts_with('<') {
        junit::parse(trimmed)
    } else {
        cargo_test::parse(input)
    }
}

pub fn parse_coverage(input: &str) -> Result<CoverageReport> {
    let trimmed = strip_bom(input).trim_start();
    if trimmed.starts_with('{') {
        coverage::parse_llvm_cov_json(trimmed)
    } else if trimmed.starts_with('<') {
        coverage::parse_cobertura(trimmed)
    } else {
        coverage::parse_lcov(trimmed)
    }
}

fn strip_bom(input: &str) -> &str {
    input.strip_prefix('\u{feff}').unwrap_or(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CoverageFormat;

    #[test]
    fn detects_test_formats() {
        let junit_cases = parse_tests(
            "\u{feff}<?xml version=\"1.0\"?><testsuite><testcase name=\"a\"/></testsuite>",
        )
        .unwrap();
        assert_eq!(junit_cases.len(), 1);

        let cargo_cases = parse_tests("running 1 test\ntest foo ... ok\n").unwrap();
        assert_eq!(cargo_cases.len(), 1);
    }

    #[test]
    fn detects_coverage_formats() {
        let lcov = parse_coverage("SF:src/lib.rs\nDA:1,1\nend_of_record\n").unwrap();
        assert_eq!(lcov.format, CoverageFormat::Lcov);

        let json = parse_coverage(
            r#"{"type":"llvm.coverage.json.export","data":[{"totals":{"lines":{"count":2,"covered":1}}}]}"#,
        )
        .unwrap();
        assert_eq!(json.format, CoverageFormat::LlvmCovJson);

        let cob = parse_coverage("<coverage lines-valid=\"4\" lines-covered=\"3\"/>").unwrap();
        assert_eq!(cob.format, CoverageFormat::Cobertura);
    }
}
