//! Generic repository-quality checks used by Cntryl repositories.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::Args;
use regex::Regex;
use serde::Deserialize;
use walkdir::WalkDir;

fn root(path: &Path) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("failed to resolve repository root {}", path.display()))?;
    Ok(crate::cargo_scope::discover(&path)?.map_or(path, |scope| scope.workspace_root))
}

fn read_config<T: for<'de> Deserialize<'de> + Default>(
    root: &Path,
    path: &Option<PathBuf>,
) -> Result<T> {
    let path = path
        .clone()
        .unwrap_or_else(|| PathBuf::from(".cntryl/repository.toml"));
    let path = root.join(path);
    if !path.is_file() {
        return Ok(T::default());
    }
    toml::from_str(
        &fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?,
    )
    .with_context(|| format!("failed to parse {}", path.display()))
}

#[derive(Debug, Deserialize, Default)]
struct RepositoryConfig {
    #[serde(default)]
    docs: DocsConfig,
    #[serde(default)]
    benchmarks: BenchmarkConfig,
    #[serde(default)]
    module_sizes: ModuleSizeConfig,
}

#[derive(Debug, Args, Clone)]
pub struct ValidateDocsArgs {
    #[arg(long, default_value = ".")]
    pub root: PathBuf,
    #[arg(long)]
    pub config: Option<PathBuf>,
}

#[derive(Debug, Deserialize, Default)]
struct DocsConfig {
    #[serde(default)]
    required: Vec<String>,
    #[serde(default)]
    exclude_paths: Vec<String>,
    #[serde(default)]
    forbidden_paths: Vec<String>,
    #[serde(default)]
    forbidden_text: Vec<String>,
}

pub fn validate_docs(args: ValidateDocsArgs) -> Result<i32> {
    let root = root(&args.root)?;
    let config = read_config::<RepositoryConfig>(&root, &args.config)?.docs;
    let markdown: Vec<PathBuf> = WalkDir::new(&root)
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            !(entry.depth() > 0
                && (name == "target"
                    || name.starts_with('.')
                    || is_excluded(&root, entry.path(), &config.exclude_paths)))
        })
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "md")
        })
        .map(|entry| entry.into_path())
        .collect();
    let names: BTreeSet<String> = markdown.iter().map(|path| relative(&root, path)).collect();
    let mut errors = Vec::new();
    for path in &config.required {
        if !names.contains(path) {
            errors.push(format!("missing required document: {path}"));
        }
    }
    for path in &config.forbidden_paths {
        if names.contains(path) {
            errors.push(format!("forbidden document is present: {path}"));
        }
    }
    let documents = markdown
        .into_iter()
        .map(|path| {
            let text = fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            Ok((path, text))
        })
        .collect::<Result<Vec<_>>>()?;
    let headings: BTreeMap<_, _> = documents
        .iter()
        .map(|(path, text)| (relative(&root, path), heading_ids(text)))
        .collect();
    for (path, text) in &documents {
        let name = relative(&root, path);
        for marker in &config.forbidden_text {
            if text.contains(marker) {
                errors.push(format!("{name}: forbidden documentation text {marker:?}"));
            }
        }
        for (target, anchor) in markdown_links(text) {
            if target.is_empty() || target.contains("://") || target.starts_with("mailto:") {
                continue;
            }
            let target_path = path.parent().unwrap_or(&root).join(&target);
            let target_path = target_path.canonicalize().unwrap_or(target_path);
            if !target_path.is_file()
                && !(target_path.is_dir() && target_path.join("README.md").is_file())
            {
                errors.push(format!("{name}: broken local link {target}"));
            }
            if let Some(anchor) = anchor {
                let target_name = relative(&root, &target_path);
                let valid = if let Some((first, last)) = source_line_range(&anchor) {
                    target_path.is_file()
                        && fs::read_to_string(&target_path)
                            .is_ok_and(|text| first <= last && last <= text.lines().count())
                } else {
                    headings
                        .get(&target_name)
                        .is_some_and(|ids| ids.contains(&slug(&anchor)))
                };
                if !valid {
                    errors.push(format!("{name}: broken anchor {target}#{anchor}"));
                }
            }
        }
    }
    if errors.is_empty() {
        println!("validated {} Markdown documents", documents.len());
        return Ok(0);
    }
    for error in errors {
        eprintln!("error: {error}");
    }
    Ok(1)
}

fn is_excluded(root: &Path, path: &Path, excluded: &[String]) -> bool {
    let name = relative(root, path);
    excluded.iter().any(|prefix| {
        let prefix = prefix.trim_end_matches('/');
        name == prefix || name.starts_with(&format!("{prefix}/"))
    })
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn slug(value: &str) -> String {
    value
        .chars()
        .map(|ch| ch.to_ascii_lowercase())
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == ' ' || *ch == '-')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
}

fn heading_ids(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix('#'))
        .filter(|line| line.starts_with('#') || line.starts_with(' '))
        .map(|line| slug(line.trim_matches('#').trim()))
        .collect()
}

fn source_line_range(anchor: &str) -> Option<(usize, usize)> {
    let range = anchor.strip_prefix('L')?;
    let (first, last) = range.split_once("-L").unwrap_or((range, range));
    if first.is_empty()
        || last.is_empty()
        || !first.bytes().all(|byte| byte.is_ascii_digit())
        || !last.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let first = first.parse::<usize>().ok()?;
    let last = last.parse::<usize>().ok()?;
    (first > 0 && last > 0).then_some((first, last))
}

fn markdown_links(text: &str) -> Vec<(String, Option<String>)> {
    let Ok(re) = Regex::new(r"\[[^\]]*\]\(([^)#\s]*)(?:#([^)]*))?\)") else {
        return Vec::new();
    };
    re.captures_iter(text)
        .map(|capture| {
            (
                capture[1].to_string(),
                capture.get(2).map(|m| m.as_str().to_string()),
            )
        })
        .collect()
}

#[derive(Debug, Args, Clone)]
pub struct ValidateBenchmarksArgs {
    #[arg(long, default_value = ".")]
    pub root: PathBuf,
    #[arg(long)]
    pub config: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct BenchmarkConfig {
    #[serde(default = "default_benchmark_docs")]
    documentation: Vec<String>,
    #[serde(default = "default_benchmark_workflow")]
    workflow: String,
    #[serde(default)]
    additional_workflows: Vec<String>,
    #[serde(default)]
    manual_targets: BTreeMap<String, String>,
    #[serde(default)]
    not_pr_gate_phrase: Option<String>,
}

impl Default for BenchmarkConfig {
    fn default() -> Self {
        Self {
            documentation: default_benchmark_docs(),
            workflow: default_benchmark_workflow(),
            additional_workflows: Vec::new(),
            manual_targets: BTreeMap::new(),
            not_pr_gate_phrase: None,
        }
    }
}
fn default_benchmark_docs() -> Vec<String> {
    vec![
        "docs/development/benchmarks.md".into(),
        "docs/development/performance-targets.md".into(),
        "docs/operations/performance-tuning.md".into(),
    ]
}
fn default_benchmark_workflow() -> String {
    ".github/workflows/bench.yml".into()
}

fn cargo_glob_matches(pattern: &str, value: &str) -> bool {
    let Some((prefix, tail)) = pattern.split_once('*') else {
        return pattern == value;
    };
    let Some(mut remainder) = value.strip_prefix(prefix) else {
        return false;
    };
    let middle = if pattern.ends_with('*') {
        tail
    } else {
        let (middle, suffix) = tail.rsplit_once('*').unwrap_or(("", tail));
        let Some(rest) = remainder.strip_suffix(suffix) else {
            return false;
        };
        remainder = rest;
        middle
    };
    for part in middle.split('*') {
        let Some(offset) = remainder.find(part) else {
            return false;
        };
        remainder = &remainder[offset + part.len()..];
    }
    true
}

pub fn validate_benchmarks(args: ValidateBenchmarksArgs) -> Result<i32> {
    let root = root(&args.root)?;
    let config = read_config::<RepositoryConfig>(&root, &args.config)?.benchmarks;
    let scope = crate::cargo_scope::discover(&root)?.context("repository has no Cargo manifest")?;
    let registered: BTreeSet<(String, String)> = scope
        .packages
        .iter()
        .flat_map(|package| {
            package
                .targets
                .iter()
                .filter(|target| target.kind.iter().any(|kind| kind == "bench"))
                .map(|target| (package.name.clone(), target.name.clone()))
        })
        .collect();
    let bench_re = Regex::new(r#"cargo\s+bench\b[^\n]*?--bench\s+['\"`]?([A-Za-z0-9_.*-]+)"#)?;
    let mut errors = Vec::new();
    let mut docs = String::new();
    for path in &config.documentation {
        let text = fs::read_to_string(root.join(path))
            .with_context(|| format!("failed to read {path}"))?;
        for capture in bench_re.captures_iter(&text) {
            let target = &capture[1];
            if !registered.iter().any(|(_, name)| name == target) {
                errors.push(format!("{path} advertises unregistered benchmark {target}"));
            }
        }
        if text.contains("--save-baseline") || text.contains("--baseline") {
            errors.push(format!(
                "{path} advertises obsolete Criterion baseline flags"
            ));
        }
        docs.push_str(&text);
    }
    let mut workflow_targets = Vec::new();
    for path in std::iter::once(&config.workflow).chain(&config.additional_workflows) {
        let text = fs::read_to_string(root.join(path))
            .with_context(|| format!("failed to read {path}"))?;
        if !text.contains("workflow_dispatch:") {
            errors.push(format!("benchmark workflow {path} has no manual trigger"));
        }
        if text.contains("pull_request:") {
            errors.push(format!(
                "benchmark workflow {path} must not be a pull-request gate"
            ));
        }
        workflow_targets.extend(
            crate::benchmark_workflows::selectors(&text, &root)
                .with_context(|| format!("invalid benchmark workflow {path}"))?,
        );
    }
    for (selector, reason) in &config.manual_targets {
        let (package, target) = selector
            .split_once("::")
            .map_or((None, selector.as_str()), |(package, target)| {
                (Some(package), target)
            });
        let matches: Vec<_> = registered
            .iter()
            .filter(|(name, bench)| {
                bench == target && package.is_none_or(|package| package == name)
            })
            .collect();
        if matches.is_empty() {
            errors.push(format!(
                "manual benchmark target {selector} is unregistered"
            ));
        } else if package.is_none() && matches.len() > 1 {
            errors.push(format!(
                "manual benchmark target {selector} is ambiguous; use package::target"
            ));
        }
        if reason.trim().is_empty() {
            errors.push(format!("manual benchmark target {selector} has no reason"));
        }
        if !bench_re
            .captures_iter(&docs)
            .any(|capture| &capture[1] == target)
        {
            errors.push(format!(
                "manual benchmark target {selector} has no documented command"
            ));
        }
    }
    for (package, target) in &registered {
        let qualified = format!("{package}::{target}");
        if config.manual_targets.contains_key(&qualified)
            || (config.manual_targets.contains_key(target)
                && registered.iter().filter(|(_, name)| name == target).count() == 1)
        {
            continue;
        }
        if !workflow_targets.iter().any(|selector| {
            let package_matches = selector.package.as_ref().map_or_else(
                || selector.workspace || scope.default_members.contains(package),
                |name| cargo_glob_matches(name, package),
            );
            package_matches
                && !selector
                    .excluded
                    .iter()
                    .any(|pattern| cargo_glob_matches(pattern, package))
                && cargo_glob_matches(&selector.target, target)
        }) {
            errors.push(format!(
                "benchmark workflow does not execute {target} (package {package})"
            ));
        }
    }
    if let Some(phrase) = config.not_pr_gate_phrase {
        if !docs.contains(&phrase) {
            errors.push(format!(
                "benchmark docs do not contain required phrase {phrase:?}"
            ));
        }
    }
    if errors.is_empty() {
        println!("benchmark contract matches Cargo metadata and workflow coverage");
        return Ok(0);
    }
    for error in errors {
        eprintln!("error: {error}");
    }
    Ok(1)
}

#[derive(Debug, Args, Clone)]
pub struct CheckModuleSizesArgs {
    #[arg(long, default_value = ".")]
    pub root: PathBuf,
    #[arg(long)]
    pub config: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct ModuleSizeConfig {
    #[serde(default = "default_warn")]
    warn_lines: usize,
    #[serde(default = "default_max")]
    max_lines: usize,
    #[serde(default)]
    allowlist: Vec<String>,
    #[serde(default)]
    legacy_allowlist: Vec<String>,
}
impl Default for ModuleSizeConfig {
    fn default() -> Self {
        Self {
            warn_lines: default_warn(),
            max_lines: default_max(),
            allowlist: Vec::new(),
            legacy_allowlist: Vec::new(),
        }
    }
}
fn default_warn() -> usize {
    1_200
}
fn default_max() -> usize {
    1_600
}

pub fn check_module_sizes(args: CheckModuleSizesArgs) -> Result<i32> {
    let root = root(&args.root)?;
    let config = read_config::<RepositoryConfig>(&root, &args.config)?.module_sizes;
    let scope = crate::cargo_scope::discover(&root)?;
    let roots = scope.as_ref().map_or_else(
        || vec![root.clone()],
        |scope| scope.member_roots.iter().cloned().collect(),
    );
    let mut files = BTreeSet::new();
    for package in roots {
        let src = package.join("src");
        let mut entries = WalkDir::new(&src).into_iter();
        while let Some(entry) = entries.next() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) if error.depth() == 0 && !src.exists() => continue,
                Err(error) => return Err(error.into()),
            };
            if entry.depth() > 0
                && entry.file_type().is_dir()
                && scope
                    .as_ref()
                    .is_some_and(|scope| !scope.member_roots.contains(entry.path()))
                && crate::cargo_scope::has_manifest(entry.path())?
            {
                entries.skip_current_dir();
                continue;
            }
            if entry.file_type().is_file()
                && entry.path().extension().is_some_and(|ext| ext == "rs")
                && entry.file_name() != "tests.rs"
            {
                files.insert(entry.into_path());
            }
        }
    }
    if let Some(scope) = &scope {
        for target in scope.packages.iter().flat_map(|package| &package.targets) {
            if target.kind.iter().any(|kind| {
                matches!(
                    kind.as_str(),
                    "lib" | "bin" | "rlib" | "cdylib" | "staticlib" | "proc-macro"
                )
            }) {
                files.insert(target.src_path.clone());
            }
        }
    }
    let mut failures = Vec::new();
    for path in files {
        let count = production_lines(&fs::read_to_string(&path)?);
        let name = relative(&root, &path);
        if count > config.warn_lines {
            println!(
                "{count:5} {name}{}",
                if config.allowlist.iter().any(|allowed| allowed == &name) {
                    " [allowlist]"
                } else {
                    ""
                }
            );
        }
        if count > config.max_lines
            && !config.allowlist.iter().any(|allowed| allowed == &name)
            && !config
                .legacy_allowlist
                .iter()
                .any(|allowed| allowed == &name)
        {
            failures.push(format!("{count:5} {name}"));
        }
    }
    if failures.is_empty() {
        return Ok(0);
    }
    eprintln!(
        "modules exceed configured maximum of {} lines:",
        config.max_lines
    );
    for failure in failures {
        eprintln!("  {failure}");
    }
    Ok(1)
}

fn production_lines(text: &str) -> usize {
    let mut count = 0;
    let mut skip = false;
    let mut depth = 0i32;
    for line in text.lines() {
        let trimmed = line.trim();
        if !skip && trimmed.contains("#[cfg(test)]") {
            skip = true;
            continue;
        }
        if skip {
            depth += line.matches('{').count() as i32;
            depth -= line.matches('}').count() as i32;
            if depth <= 0 && (line.contains('{') || line.contains(';')) {
                skip = false;
            }
        } else if !trimmed.is_empty() && !trimmed.starts_with("//") {
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::is_excluded;
    use std::path::Path;

    #[test]
    fn should_exclude_configured_directory_and_children() {
        let root = Path::new("/repo");
        assert!(is_excluded(
            root,
            Path::new("/repo/ui/node_modules/pkg/readme.md"),
            &["ui/node_modules".into()]
        ));
        assert!(!is_excluded(
            root,
            Path::new("/repo/ui/docs/readme.md"),
            &["ui/node_modules".into()]
        ));
    }
}

#[derive(Debug, Args, Clone)]
pub struct TestWatchdogArgs {
    #[arg(long)]
    pub suite: Option<String>,
    #[arg(long, short)]
    pub package: Option<String>,
    #[arg(long)]
    pub all: bool,
    #[arg(long)]
    pub pattern: Option<String>,
    #[arg(long, default_value_t = 60)]
    pub timeout: u64,
    #[arg(long)]
    pub continue_on_fail: bool,
    #[arg(long, default_value = ".")]
    pub root: PathBuf,
}

pub fn test_watchdog(args: TestWatchdogArgs) -> Result<i32> {
    if args.suite.is_none() && !args.all {
        bail!("provide --suite <name> or --all");
    }
    let root = root(&args.root)?;
    let scope = crate::cargo_scope::discover(&root)?.context("repository has no Cargo manifest")?;
    if args
        .package
        .as_ref()
        .is_some_and(|name| !scope.packages.iter().any(|package| &package.name == name))
    {
        bail!(
            "package {:?} is not a workspace member",
            args.package.as_deref().unwrap_or_default()
        );
    }
    let mut suites: Vec<_> = scope
        .packages
        .iter()
        .filter(|package| {
            args.package
                .as_ref()
                .is_none_or(|name| name == &package.name)
        })
        .flat_map(|package| {
            package
                .targets
                .iter()
                .filter(|target| target.kind.iter().any(|kind| kind == "test"))
                .map(|target| (package.name.clone(), target.name.clone()))
        })
        .filter(|(_, suite)| args.suite.as_ref().is_none_or(|selected| selected == suite))
        .collect();
    suites.sort();
    if let Some(suite) = &args.suite {
        if suites.is_empty() {
            bail!(
                "integration test suite {suite:?} was not found in the selected workspace packages"
            );
        }
        if suites.len() > 1 {
            bail!("integration test suite {suite:?} exists in multiple packages; select one with --package");
        }
    }
    if suites.is_empty() {
        bail!("no integration test suites found in the selected workspace packages");
    }
    let mut failed = false;
    for (package, suite) in suites {
        let output = Command::new("cargo")
            .args([
                "test",
                "--package",
                &package,
                "--test",
                &suite,
                "--",
                "--list",
            ])
            .current_dir(&root)
            .output()
            .with_context(|| format!("failed to list tests in {suite}"))?;
        if !output.status.success() {
            eprint!("{}", String::from_utf8_lossy(&output.stdout));
            eprint!("{}", String::from_utf8_lossy(&output.stderr));
            return Ok(2);
        }
        for line in String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_suffix(": test"))
        {
            if args
                .pattern
                .as_ref()
                .is_some_and(|pattern| !format!("{package}::{suite}::{line}").contains(pattern))
            {
                continue;
            }
            println!(
                "=== RUN {package}::{suite}::{line} (timeout {}s) ===",
                args.timeout
            );
            let status = run_test(&root, &package, &suite, line, args.timeout)?;
            if status != 0 {
                failed = true;
                if !args.continue_on_fail {
                    return Ok(if status == 124 { 124 } else { 2 });
                }
            }
        }
    }
    Ok(if failed { 2 } else { 0 })
}

fn run_test(root: &Path, package: &str, suite: &str, name: &str, timeout: u64) -> Result<i32> {
    let mut child = Command::new("cargo")
        .args([
            "test",
            "--package",
            package,
            "--test",
            suite,
            name,
            "--",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .current_dir(root)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code().unwrap_or(1));
        }
        if start.elapsed() >= Duration::from_secs(timeout) {
            child.kill()?;
            let _ = child.wait();
            eprintln!("=== TIMEOUT {suite}::{name} ===");
            return Ok(124);
        }
        thread::sleep(Duration::from_millis(100));
    }
}
