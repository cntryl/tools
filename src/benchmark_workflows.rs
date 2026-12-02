//! Resolve Cargo benchmark selectors in each job's own static matrix.
use std::path::Path;

use anyhow::{Context, Result};
use regex::Regex;
use serde_yaml_ng::{Mapping, Value};

fn matches(row: &Mapping, pattern: &Mapping) -> bool {
    pattern
        .iter()
        .all(|(key, value)| row.get(key) == Some(value))
}

fn matrix_rows(matrix: &Value) -> Vec<Mapping> {
    let Some(matrix) = matrix.as_mapping() else {
        return Vec::new();
    };
    let axes: Vec<_> = matrix
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), Some("include" | "exclude")))
        .collect();
    let mut rows = vec![Mapping::new()];
    for (key, values) in &axes {
        let Some(values) = values.as_sequence() else {
            return Vec::new();
        };
        rows = rows
            .into_iter()
            .flat_map(|row| {
                values.iter().map(move |value| {
                    let mut row = row.clone();
                    row.insert((*key).clone(), value.clone());
                    row
                })
            })
            .collect();
    }
    if let Some(excludes) = matrix.get("exclude").and_then(Value::as_sequence) {
        rows.retain(|row| {
            !excludes
                .iter()
                .filter_map(Value::as_mapping)
                .any(|item| matches(row, item))
        });
    }
    if let Some(includes) = matrix.get("include").and_then(Value::as_sequence) {
        if axes.is_empty() {
            rows.clear();
        }
        for include in includes.iter().filter_map(Value::as_mapping) {
            let mut merged = false;
            for row in &mut rows {
                if !axes.is_empty()
                    && axes.iter().all(|(key, _)| {
                        include
                            .get(*key)
                            .is_none_or(|value| row.get(*key) == Some(value))
                    })
                {
                    row.extend(include.clone());
                    merged = true;
                }
            }
            if !merged {
                rows.push(include.clone());
            }
        }
    }
    rows
}

#[derive(Debug)]
pub(crate) struct Selector {
    pub(crate) target: String,
    pub(crate) package: Option<String>,
    pub(crate) workspace: bool,
    pub(crate) excluded: Vec<String>,
}

fn value_for_row(value: &str, row: &Mapping) -> Option<String> {
    if let Some(axis) = value
        .trim()
        .strip_prefix("${{")
        .and_then(|value| value.strip_suffix("}}"))
    {
        let axis = axis.trim().strip_prefix("matrix.")?;
        return row.get(axis).and_then(Value::as_str).map(str::to_owned);
    }
    Some(value.to_string())
}

fn complete_argument(command: &str, end: usize) -> bool {
    command[end..]
        .chars()
        .next()
        .is_none_or(|ch| ch.is_whitespace() || matches!(ch, '\'' | '"' | ';' | '&' | '|' | ')'))
}

fn command_selectors(run: &str, rows: &[Mapping]) -> Result<Vec<Selector>> {
    let commands = Regex::new(r"(?m)cargo\s+bench\b[^\n]*")?;
    let target = Regex::new(
        r#"--bench(?:\s+|=)['\"]?(\$\{\{\s*matrix\.[A-Za-z0-9_]+\s*\}\}|[A-Za-z0-9_.*-]+)"#,
    )?;
    let package = Regex::new(
        r#"(?:^|\s)(?:-p\s*|--package(?:\s+|=))['\"]?(\$\{\{\s*matrix\.[A-Za-z0-9_]+\s*\}\}|[A-Za-z0-9_.*@-]+)"#,
    )?;
    let package_flag = Regex::new(r"(?:^|\s)(?:-p\S*|--package(?:\s|=|$))")?;
    let exclude = Regex::new(
        r#"(?:^|\s)--exclude(?:\s+|=)['\"]?(\$\{\{\s*matrix\.[A-Za-z0-9_]+\s*\}\}|[A-Za-z0-9_.*-]+)"#,
    )?;
    let exclude_flag = Regex::new(r"(?:^|\s)--exclude(?:\s|=|$)")?;
    let workspace = Regex::new(r"(?:^|\s)--(?:workspace|all)(?:\s|$)")?;
    let mut selectors = Vec::new();
    for command in commands.find_iter(run) {
        let command = command.as_str();
        let targets: Vec<_> = target
            .captures_iter(command)
            .filter(|capture| complete_argument(command, capture.get(1).unwrap().end()))
            .map(|capture| capture[1].to_string())
            .collect();
        let packages: Vec<_> = package
            .captures_iter(command)
            .filter(|capture| complete_argument(command, capture.get(1).unwrap().end()))
            .map(|capture| capture[1].to_string())
            .collect();
        let excludes: Vec<_> = exclude
            .captures_iter(command)
            .filter(|capture| complete_argument(command, capture.get(1).unwrap().end()))
            .map(|capture| capture[1].to_string())
            .collect();
        if package_flag.find_iter(command).count() != packages.len()
            || exclude_flag.find_iter(command).count() != excludes.len()
        {
            continue;
        }
        for row in rows {
            let resolved_packages: Option<Vec<_>> = packages
                .iter()
                .map(|value| value_for_row(value, row))
                .collect();
            let resolved_excludes: Option<Vec<_>> = excludes
                .iter()
                .map(|value| value_for_row(value, row))
                .collect();
            let (Some(resolved_packages), Some(excluded)) = (resolved_packages, resolved_excludes)
            else {
                continue;
            };
            for target in &targets {
                let Some(target) = value_for_row(target, row) else {
                    continue;
                };
                if resolved_packages.is_empty() {
                    selectors.push(Selector {
                        target,
                        package: None,
                        workspace: workspace.is_match(command),
                        excluded: excluded.clone(),
                    });
                } else {
                    selectors.extend(resolved_packages.iter().map(|package| Selector {
                        target: target.clone(),
                        package: Some(package.split('@').next().unwrap_or(package).to_string()),
                        workspace: false,
                        excluded: excluded.clone(),
                    }));
                }
            }
        }
    }
    Ok(selectors)
}

pub(crate) fn selectors(text: &str, root: &Path) -> Result<Vec<Selector>> {
    let text = text.replace("\\\n", " ");
    let mut selectors = Vec::new();
    let document: Value = serde_yaml_ng::from_str(&text)?;
    if let Some(jobs) = document.get("jobs").and_then(Value::as_mapping) {
        for job in jobs.values() {
            let mut rows = matrix_rows(&job["strategy"]["matrix"]);
            if job
                .get("strategy")
                .and_then(|strategy| strategy.get("matrix"))
                .is_none()
            {
                rows.push(Mapping::new());
            }
            if let Some(steps) = job.get("steps").and_then(Value::as_sequence) {
                for run in steps
                    .iter()
                    .filter_map(|step| step.get("run").and_then(Value::as_str))
                {
                    selectors.extend(command_selectors(run, &rows)?);
                }
            }
            if let (Some(uses), Some(bench)) = (
                job.get("uses").and_then(Value::as_str),
                job["with"].get("bench").and_then(Value::as_str),
            ) {
                if let Some(path) = uses.strip_prefix("./.github/workflows/") {
                    if !path.contains('/') && !path.contains('\\') {
                        let path = root.join(".github/workflows").join(path);
                        let callee = std::fs::read_to_string(&path).with_context(|| {
                            format!("failed to read reusable workflow {}", path.display())
                        })?;
                        let callee: Value = serde_yaml_ng::from_str(&callee)?;
                        if let Some(workspace) = reusable_runs_bench_input(&callee)? {
                            for row in &rows {
                                if let Some(target) = value_for_row(bench, row) {
                                    selectors.push(Selector {
                                        target,
                                        package: None,
                                        workspace,
                                        excluded: Vec::new(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    } else if let Some(run) = document.get("run").and_then(Value::as_str) {
        selectors.extend(command_selectors(run, &[Mapping::new()])?);
    }
    Ok(selectors)
}

fn reusable_runs_bench_input(document: &Value) -> Result<Option<bool>> {
    let input = Regex::new(r"^\$\{\{\s*inputs\.bench\s*\}\}$")?;
    let commands = Regex::new(r"(?m)cargo\s+bench\b[^\n]*")?;
    let package = Regex::new(r"(?:^|\s)(?:-p|--package)(?:\s|=)")?;
    let exclude = Regex::new(r"(?:^|\s)--exclude(?:\s|=|$)")?;
    let workspace = Regex::new(r"(?:^|\s)--(?:workspace|all)(?:\s|$)")?;
    let Some(jobs) = document.get("jobs").and_then(Value::as_mapping) else {
        return Ok(None);
    };
    for job in jobs.values() {
        let Some(env) = job.get("env").and_then(Value::as_mapping) else {
            continue;
        };
        for (key, value) in env {
            let (Some(name), Some(value)) = (key.as_str(), value.as_str()) else {
                continue;
            };
            if !input.is_match(value)
                || !name
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            {
                continue;
            }
            let bench_arg = Regex::new(&format!(r#"--bench\s+['\"]?\$(?:{name}|\{{{name}\}})\b"#))?;
            if let Some(steps) = job.get("steps").and_then(Value::as_sequence) {
                for run in steps
                    .iter()
                    .filter_map(|step| step.get("run").and_then(Value::as_str))
                {
                    for command in commands.find_iter(run) {
                        let command = command.as_str();
                        if bench_arg.is_match(command)
                            && !package.is_match(command)
                            && !exclude.is_match(command)
                        {
                            return Ok(Some(workspace.is_match(command)));
                        }
                    }
                }
            }
        }
    }
    Ok(None)
}
