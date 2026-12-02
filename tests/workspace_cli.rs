use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn workspace() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "Cargo.toml", "[workspace]\nresolver = '2'\nmembers = ['crates/*']\nexclude = ['crates/excluded']\ndefault-members = ['crates/a']\n");
    for (dir, name) in [
        ("a", "workspace-a"),
        ("b", "workspace-b"),
        ("excluded", "excluded"),
    ] {
        write(root.path(), &format!("crates/{dir}/Cargo.toml"), &format!("[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2021'\nautobenches = false\n[[test]]\nname = 'shared'\npath = 'custom/test.rs'\n[[bench]]\nname = 'bench_{dir}'\npath = 'custom/bench.rs'\n"));
        write(
            root.path(),
            &format!("crates/{dir}/src/lib.rs"),
            &format!(
                "pub fn {dir}_one() {{}}\npub fn {dir}_two() {{}}\npub fn {dir}_three() {{}}\n"
            ),
        );
        write(
            root.path(),
            &format!("crates/{dir}/custom/test.rs"),
            &format!("#[test]\nfn should_run_{dir}() {{ assert_eq!(2 + 2, 4); }}\n"),
        );
        write(
            root.path(),
            &format!("crates/{dir}/custom/bench.rs"),
            &format!("fn bench_{dir}() {{}}\nfn main() {{}}\n"),
        );
    }
    write(
        root.path(),
        "crates/a/src/nested/Cargo.toml",
        "[package]\nname='nested-excluded'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(
        root.path(),
        "crates/a/src/nested/src/lib.rs",
        "pub fn hidden_one() {}\npub fn hidden_two() {}\npub fn hidden_three() {}\n#[test]\nfn should_hidden_test() {}\n",
    );
    write(root.path(), ".cntryl/repository.toml", "[benchmarks]\ndocumentation = ['benchmarks.md']\nworkflow = 'bench.yml'\n[module_sizes]\nwarn_lines = 1\nmax_lines = 2\n");
    write(
        root.path(),
        "benchmarks.md",
        "# Benchmarks\n\nUse `cargo bench --bench bench_a` or `cargo bench --bench bench_b`.\n",
    );
    write(
        root.path(),
        "bench.yml",
        "on:\n  workflow_dispatch:\nrun: cargo bench --workspace --bench 'bench_*'\n",
    );
    root
}

fn run(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cntryl-tools"))
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn should_validate_all_workspace_benchmarks_from_a_member() {
    let root = workspace();
    let output = run(&root.path().join("crates/a"), &["validate-benchmarks"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    write(
        root.path(),
        "bench.yml",
        "on:\n  workflow_dispatch:\nrun: cargo bench --bench bench_a\n",
    );
    let output = run(root.path(), &["validate-benchmarks"]);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(error.contains("does not execute bench_b"), "{error}");
    assert!(!error.contains("bench_excluded"), "{error}");
}

#[test]
fn should_not_treat_a_package_selected_benchmark_as_covering_another_package() {
    let root = workspace();
    for package in ["a", "b"] {
        let path = format!("crates/{package}/Cargo.toml");
        let manifest = fs::read_to_string(root.path().join(&path)).unwrap();
        write(
            root.path(),
            &path,
            &manifest.replace(&format!("bench_{package}"), "shared_bench"),
        );
    }
    write(
        root.path(),
        "benchmarks.md",
        "Run `cargo bench --bench shared_bench`.\n",
    );
    write(root.path(), "bench.yml", "on:\n  workflow_dispatch:\njobs:\n  bench:\n    steps:\n      - run: cargo bench -p workspace-a --bench shared_bench\n");
    let output = run(root.path(), &["validate-benchmarks"]);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        error.contains("shared_bench (package workspace-b)"),
        "{error}"
    );
    assert!(
        !error.contains("shared_bench (package workspace-a)"),
        "{error}"
    );
}

#[test]
fn should_only_credit_default_members_for_an_unqualified_benchmark() {
    let root = workspace();
    write(
        root.path(),
        "bench.yml",
        "on:\n  workflow_dispatch:\nrun: cargo bench --bench 'bench_*'\n",
    );
    let output = run(root.path(), &["validate-benchmarks"]);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(error.contains("bench_b (package workspace-b)"), "{error}");
}

#[test]
fn should_respect_package_options_and_exclusions_in_benchmark_commands() {
    let root = workspace();
    write(root.path(), "bench.yml", "on:\n  workflow_dispatch:\nrun: cargo bench --workspace --exclude 'workspace-*b' --bench=bench_a --bench=bench_b\n");
    let output = run(root.path(), &["validate-benchmarks"]);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(error.contains("bench_b (package workspace-b)"), "{error}");
    assert!(!error.contains("bench_a (package workspace-a)"), "{error}");
    write(root.path(), "bench.yml", "on:\n  workflow_dispatch:\nrun: cargo bench --package=workspace-a -pworkspace-b --bench=bench_a --bench=bench_b\n");
    let output = run(root.path(), &["validate-benchmarks"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    write(root.path(), "bench.yml", "on:\n  workflow_dispatch:\nrun: cargo bench -p 'workspace-*' --bench=bench_a --bench=bench_b\n");
    let output = run(root.path(), &["validate-benchmarks"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    write(
        root.path(),
        "bench.yml",
        "on:\n  workflow_dispatch:\nrun: cargo bench --all --bench=bench_a --bench=bench_b\n",
    );
    let output = run(root.path(), &["validate-benchmarks"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn should_not_credit_partially_parsed_package_patterns() {
    let root = workspace();
    write(root.path(), "bench.yml", "on:\n  workflow_dispatch:\njobs:\n  a:\n    steps:\n      - run: cargo bench -p 'workspace-a?' --bench bench_a\n  b:\n    steps:\n      - run: cargo bench -p workspace-b --bench bench_b\n");
    let output = run(root.path(), &["validate-benchmarks"]);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(error.contains("bench_a (package workspace-a)"), "{error}");
    assert!(!error.contains("bench_b (package workspace-b)"), "{error}");
}

#[test]
fn should_check_member_module_sizes_without_scanning_excluded_packages() {
    let root = workspace();
    let output = run(&root.path().join("crates/a"), &["check-module-sizes"]);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(error.contains("crates/a/src/lib.rs"), "{error}");
    assert!(error.contains("crates/b/src/lib.rs"), "{error}");
    assert!(!error.contains("crates/excluded"), "{error}");
    assert!(!error.contains("nested/src"), "{error}");
}

#[test]
fn should_check_custom_library_entry_paths() {
    let root = workspace();
    let path = root.path().join("crates/b/Cargo.toml");
    let manifest = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        format!("{manifest}\n[lib]\npath = 'custom/library.rs'\n"),
    )
    .unwrap();
    write(
        root.path(),
        "crates/b/custom/library.rs",
        "pub fn first() {}\npub fn second() {}\npub fn third() {}\n",
    );
    let output = run(root.path(), &["check-module-sizes"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("crates/b/custom/library.rs"));
}

#[test]
fn should_include_root_package_alongside_workspace_members() {
    let root = workspace();
    let path = root.path().join("Cargo.toml");
    let manifest = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        format!("[package]\nname='workspace-root'\nversion='0.1.0'\nedition='2021'\n{manifest}"),
    )
    .unwrap();
    write(
        root.path(),
        "src/lib.rs",
        "#[test]\nfn should_include_root_test() {}\n",
    );
    let output = run(root.path(), &["generate-inventory"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let inventory = fs::read_to_string(root.path().join("inventory.md")).unwrap();
    assert!(inventory.contains("should_include_root_test"));
    assert!(inventory.contains("should_run_b"));
}

#[test]
fn should_inventory_member_targets_from_a_member_directory() {
    let root = workspace();
    let output = run(&root.path().join("crates/a"), &["generate-inventory"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let inventory = fs::read_to_string(root.path().join("inventory.md")).unwrap();
    assert!(inventory.contains("crates/a/custom/test.rs"));
    assert!(inventory.contains("should_run_b"));
    assert!(inventory.contains("bench_b"));
    assert!(!inventory.contains("crates/excluded"));
    assert!(!inventory.contains("nested/src"));
    assert!(!inventory.contains("should_hidden_test"));
}

#[test]
fn should_follow_custom_test_target_modules_for_validation_and_inventory() {
    let root = workspace();
    write(
        root.path(),
        "crates/a/custom/test.rs",
        "#[path = \"cases/outer.rs\"]\nmod outer;\n",
    );
    write(
        root.path(),
        "crates/a/custom/cases/outer.rs",
        "mod nested;\n",
    );
    write(root.path(), "crates/a/custom/cases/outer/nested.rs", "#[test]\nfn missing_prefix() { assert!(true); }\n#[test]\nfn should_find_nested_test() { assert!(true); }\n");
    let output = run(root.path(), &["validate-tests", "--json", "results.json"]);
    assert!(!output.status.success());
    let results = fs::read_to_string(root.path().join("results.json")).unwrap();
    assert!(
        results.contains("crates/a/custom/cases/outer/nested.rs"),
        "{results}"
    );
    assert!(results.contains("missing_prefix"), "{results}");
    let output = run(root.path(), &["generate-inventory"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let inventory = fs::read_to_string(root.path().join("inventory.md")).unwrap();
    assert!(inventory.contains("should_find_nested_test"), "{inventory}");
}

#[test]
fn should_scan_conditional_custom_target_module_paths() {
    let root = workspace();
    write(
        root.path(),
        "crates/a/custom/test.rs",
        "#[cfg_attr(feature = \"alternate\", path = \"alternate.rs\")]\nmod cases;\n",
    );
    write(
        root.path(),
        "crates/a/custom/cases.rs",
        "#[test]\nfn should_find_default_path() {}\n",
    );
    write(
        root.path(),
        "crates/a/custom/alternate.rs",
        "#[test]\nfn should_find_alternate_path() {}\n",
    );
    let output = run(root.path(), &["generate-inventory"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let inventory = fs::read_to_string(root.path().join("inventory.md")).unwrap();
    assert!(
        inventory.contains("should_find_default_path"),
        "{inventory}"
    );
    assert!(
        inventory.contains("should_find_alternate_path"),
        "{inventory}"
    );
}

#[test]
fn should_resolve_package_and_benchmark_from_the_same_matrix_row() {
    let root = workspace();
    write(root.path(), "bench.yml", "on:\n  workflow_dispatch:\njobs:\n  bench:\n    strategy:\n      matrix:\n        include:\n          - package: workspace-a\n            bench: bench_a\n          - package: workspace-b\n            bench: bench_b\n    steps:\n      - run: cargo bench -p '${{ matrix.package }}' --bench '${{ matrix.bench }}'\n");
    let output = run(root.path(), &["validate-benchmarks"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let workflow = fs::read_to_string(root.path().join("bench.yml"))
        .unwrap()
        .replace("package: workspace-b", "package: workspace-a");
    write(root.path(), "bench.yml", &workflow);
    let output = run(root.path(), &["validate-benchmarks"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("bench_b (package workspace-b)"));
}

#[test]
fn should_credit_a_reusable_workflow_only_when_it_runs_the_bench_input() {
    let root = workspace();
    write(root.path(), "bench.yml", "on:\n  workflow_dispatch:\njobs:\n  a:\n    steps:\n      - run: cargo bench -p workspace-a --bench bench_a\n  b:\n    uses: ./.github/workflows/reusable.yml\n    with:\n      bench: bench_b\n");
    write(root.path(), ".github/workflows/reusable.yml", "on:\n  workflow_call:\njobs:\n  bench:\n    env:\n      BENCH_NAME: '${{ inputs.bench }}'\n    steps:\n      - run: cargo bench --workspace --bench \"$BENCH_NAME\"\n");
    let output = run(root.path(), &["validate-benchmarks"]);
    // The reusable command selects all members. It must retain that selection.
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    write(root.path(), ".github/workflows/reusable.yml", "on:\n  workflow_call:\njobs:\n  bench:\n    env:\n      BENCH_NAME: '${{ inputs.bench }}'\n    steps:\n      - run: cargo bench --workspace --exclude workspace-b --bench \"$BENCH_NAME\"\n");
    let output = run(root.path(), &["validate-benchmarks"]);
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("bench_b (package workspace-b)"));
    write(root.path(), ".github/workflows/reusable.yml", "on:\n  workflow_call:\njobs:\n  bench:\n    env:\n      BENCH_NAME: '${{ inputs.bench }}'\n    steps:\n      - run: echo \"$BENCH_NAME\"\n");
    let output = run(root.path(), &["validate-benchmarks"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("bench_b (package workspace-b)"));
}

#[test]
fn should_validate_workspace_docs_from_a_member_directory() {
    let root = workspace();
    let output = run(&root.path().join("crates/a"), &["validate-docs"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("validated 1 Markdown documents"));
}

#[test]
fn should_write_summary_to_the_workspace_target_directory() {
    let root = workspace();
    let target = root.path().join("custom-target");
    let output = Command::new(env!("CARGO_BIN_EXE_cntryl-tools"))
        .current_dir(root.path().join("crates/a"))
        .env("CARGO_TARGET_DIR", &target)
        .arg("summarize-benchmarks")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(target.join("bench_results.json").is_file());
    assert!(!root
        .path()
        .join("crates/a/target/bench_results.json")
        .exists());
}

#[test]
fn should_run_duplicate_named_suites_in_each_workspace_package() {
    let root = workspace();
    let output = run(root.path(), &["test-watchdog", "--all", "--timeout", "20"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("workspace-a::shared::should_run_a"),
        "{stdout}"
    );
    assert!(
        stdout.contains("workspace-b::shared::should_run_b"),
        "{stdout}"
    );
    assert!(!stdout.contains("excluded::shared"), "{stdout}");
}

#[test]
fn should_require_a_package_for_an_ambiguous_suite() {
    let root = workspace();
    let output = run(root.path(), &["test-watchdog", "--suite", "shared"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("select one with --package"));
    let output = run(
        root.path(),
        &[
            "test-watchdog",
            "--suite",
            "shared",
            "--package",
            "workspace-b",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("workspace-b::shared::should_run_b"),
        "{stdout}"
    );
    assert!(!stdout.contains("workspace-a::shared"), "{stdout}");
}
