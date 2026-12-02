use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Utc;
use clap::Args;
use regex::Regex;
use walkdir::WalkDir;

#[derive(Debug, Args, Clone)]
pub struct GenerateInventoryArgs {
    #[arg(long, default_value = ".")]
    pub root: PathBuf,
    #[arg(long, default_value = "inventory.md")]
    pub output: PathBuf,
}

pub fn run(args: &GenerateInventoryArgs) -> Result<i32> {
    let root = args
        .root
        .canonicalize()
        .with_context(|| format!("failed to resolve repository root {}", args.root.display()))?;
    let scope = crate::cargo_scope::discover(&root)?;
    let root = scope
        .as_ref()
        .map_or(root, |scope| scope.workspace_root.clone());
    let roots = scope.as_ref().map_or_else(
        || vec![root.clone()],
        |scope| scope.member_roots.iter().cloned().collect(),
    );
    let mut src_tests = BTreeMap::new();
    let mut integration_tests = BTreeMap::new();
    let mut benches = BTreeMap::new();
    for package in roots {
        src_tests.extend(gather_tests(&root, &package.join("src"), scope.as_ref())?);
        integration_tests.extend(gather_tests(&root, &package.join("tests"), scope.as_ref())?);
        benches.extend(gather_benches(
            &root,
            &package.join("benches"),
            scope.as_ref(),
        )?);
    }
    if let Some(scope) = &scope {
        for package in &scope.packages {
            let Some(package_root) = package.manifest_path.parent() else {
                continue;
            };
            for target in &package.targets {
                if target.kind.iter().any(|kind| kind == "test") {
                    if target.src_path.starts_with(package_root.join("src"))
                        || target.src_path.starts_with(package_root.join("tests"))
                    {
                        integration_tests.extend(gather_tests(&root, &target.src_path, None)?);
                    } else {
                        for file in crate::target_modules::discover(&target.src_path)? {
                            integration_tests.extend(gather_tests(&root, &file, None)?);
                        }
                    }
                } else if target.kind.iter().any(|kind| kind == "bench") {
                    if target.src_path.starts_with(package_root.join("benches")) {
                        benches.extend(gather_benches(&root, &target.src_path, None)?);
                    } else {
                        for file in crate::target_modules::discover(&target.src_path)? {
                            benches.extend(gather_benches(&root, &file, None)?);
                        }
                    }
                }
            }
        }
    }
    let markdown = render_markdown(&src_tests, &integration_tests, &benches);

    let output_path = root.join(&args.output);
    fs::write(&output_path, markdown.as_bytes())
        .with_context(|| format!("failed to write {}", output_path.display()))?;

    println!("Wrote inventory to {}", output_path.display());
    println!(
        "Found {} src tests in {} files",
        src_tests.values().map(Vec::len).sum::<usize>(),
        src_tests.len()
    );
    println!(
        "Found {} integration tests in {} files",
        integration_tests.values().map(Vec::len).sum::<usize>(),
        integration_tests.len()
    );
    println!(
        "Found {} benches/stress in {} files",
        benches.values().map(Vec::len).sum::<usize>(),
        benches.len()
    );

    Ok(0)
}

fn gather_tests(
    root: &Path,
    search_root: &Path,
    scope: Option<&crate::cargo_scope::CargoScope>,
) -> Result<BTreeMap<String, Vec<String>>> {
    let pattern = Regex::new(r"(?m)^\s*(?:async\s+)?fn\s+(should_[A-Za-z0-9_]+)")?;
    gather_named_functions(root, search_root, &pattern, scope)
}

fn gather_benches(
    root: &Path,
    search_root: &Path,
    scope: Option<&crate::cargo_scope::CargoScope>,
) -> Result<BTreeMap<String, Vec<String>>> {
    let bench_pattern = Regex::new(r"(?m)^\s*fn\s+(bench_[A-Za-z0-9_]+)")?;
    let stress_pattern = Regex::new(
        r"(?m)^\s*#\s*\[\s*(?:stress|stress_test)(?:\s*\([^]]*\))?\s*\]\s*\n\s*fn\s+([A-Za-z0-9_]+)",
    )?;

    let mut mapping = gather_named_functions(root, search_root, &bench_pattern, scope)?;
    if !search_root.exists() {
        return Ok(mapping);
    }

    for file in rust_files_under(search_root, scope)? {
        let text = fs::read_to_string(&file)
            .with_context(|| format!("failed to read {}", file.display()))?;
        let names = mapping.entry(relative_path(root, &file)).or_default();
        for captures in stress_pattern.captures_iter(&text) {
            let matched = captures
                .get(1)
                .map(|value| value.as_str())
                .unwrap_or_default();
            if !names.iter().any(|name| name == matched) {
                names.push(matched.to_string());
            }
        }
        names.sort();
    }

    mapping.retain(|_, names| !names.is_empty());
    Ok(mapping)
}

fn gather_named_functions(
    root: &Path,
    search_root: &Path,
    pattern: &Regex,
    scope: Option<&crate::cargo_scope::CargoScope>,
) -> Result<BTreeMap<String, Vec<String>>> {
    let mut mapping = BTreeMap::new();
    if !search_root.exists() {
        return Ok(mapping);
    }

    for file in rust_files_under(search_root, scope)? {
        let text = fs::read_to_string(&file)
            .with_context(|| format!("failed to read {}", file.display()))?;
        let mut names = Vec::new();
        for captures in pattern.captures_iter(&text) {
            let matched = captures
                .get(1)
                .map(|value| value.as_str())
                .unwrap_or_default();
            if is_commented_out(&text, captures.get(0).map_or(0, |value| value.start())) {
                continue;
            }
            names.push(matched.to_string());
        }

        if !names.is_empty() {
            names.sort();
            names.dedup();
            mapping.insert(relative_path(root, &file), names);
        }
    }

    Ok(mapping)
}

fn is_commented_out(text: &str, match_start: usize) -> bool {
    let line_start = text[..match_start].rfind('\n').map_or(0, |index| index + 1);
    let prefix = text[line_start..match_start].trim();
    prefix.starts_with("//") || prefix.starts_with("///") || prefix.starts_with("/*")
}

fn rust_files_under(
    root: &Path,
    scope: Option<&crate::cargo_scope::CargoScope>,
) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut entries = WalkDir::new(root).into_iter();
    while let Some(entry) = entries.next() {
        let entry = entry.with_context(|| format!("failed to walk {}", root.display()))?;
        if entry.depth() > 0
            && entry.file_type().is_dir()
            && scope.is_some_and(|scope| !scope.member_roots.contains(entry.path()))
            && crate::cargo_scope::has_manifest(entry.path())?
        {
            entries.skip_current_dir();
            continue;
        }
        if entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "rs") {
            files.push(entry.into_path());
        }
    }
    files.sort();
    Ok(files)
}

fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn render_markdown(
    src_tests: &BTreeMap<String, Vec<String>>,
    integration_tests: &BTreeMap<String, Vec<String>>,
    benches: &BTreeMap<String, Vec<String>>,
) -> String {
    let mut lines = Vec::new();
    let generated_at = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();

    lines.push("# Test & Bench Inventory".to_string());
    lines.push(String::new());
    lines.push(format!(
        "_Generated {generated_at} by `cntryl-tools generate-inventory`._"
    ));
    lines.push(String::new());
    lines.push("Complete inventory of all test and benchmark functions across cntryl.".to_string());
    lines.push(String::new());
    lines.push("**Src Tests**".to_string());
    lines.push(String::new());
    append_inventory_section(&mut lines, src_tests, "tests");
    lines.push("**Integration Tests (tests/)**".to_string());
    lines.push(String::new());
    append_inventory_section(&mut lines, integration_tests, "tests");
    lines.push("**Benches & Stress (benches/)**".to_string());
    lines.push(String::new());
    append_inventory_section(&mut lines, benches, "benches & stress");
    lines.join("\n")
}

fn append_inventory_section(
    lines: &mut Vec<String>,
    mapping: &BTreeMap<String, Vec<String>>,
    label: &str,
) {
    if mapping.is_empty() {
        lines.push("(none)".to_string());
        lines.push(String::new());
        return;
    }

    for (file, names) in mapping {
        lines.push(format!("- `{file}`"));
        lines.push(format!("  - {label}:"));
        for name in names {
            lines.push(format!("    - `{name}`"));
        }
        lines.push(String::new());
    }
}

#[cfg(test)]
mod tests {
    use super::gather_tests;

    #[test]
    fn should_inventory_async_test_given_a_framework_qualified_attribute() {
        // Arrange
        let root = std::env::temp_dir().join(format!(
            "cntryl-tools-async-inventory-{}",
            std::process::id()
        ));
        let tests = root.join("tests");
        std::fs::create_dir_all(&tests).expect("create fixture directory");
        std::fs::write(
            tests.join("async_test.rs"),
            "#[tokio::test]\nasync fn should_inventory_async_behavior() {}\n",
        )
        .expect("write fixture");

        // Act
        let inventory = gather_tests(&root, &root.join("tests"), None).expect("generate inventory");
        std::fs::remove_dir_all(&root).expect("remove fixture directory");

        // Assert
        assert_eq!(
            inventory.get("tests/async_test.rs"),
            Some(&vec!["should_inventory_async_behavior".to_string()])
        );
    }
}
