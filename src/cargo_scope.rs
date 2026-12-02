use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;

#[derive(Debug)]
pub(crate) struct CargoScope {
    pub(crate) workspace_root: PathBuf,
    pub(crate) target_directory: PathBuf,
    pub(crate) member_roots: BTreeSet<PathBuf>,
    pub(crate) test_files: BTreeSet<PathBuf>,
    pub(crate) packages: Vec<Package>,
    pub(crate) default_members: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Metadata {
    workspace_root: PathBuf,
    target_directory: PathBuf,
    workspace_members: Vec<String>,
    workspace_default_members: Vec<String>,
    packages: Vec<Package>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Package {
    id: String,
    pub(crate) name: String,
    pub(crate) manifest_path: PathBuf,
    pub(crate) targets: Vec<Target>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Target {
    pub(crate) name: String,
    pub(crate) kind: Vec<String>,
    pub(crate) src_path: PathBuf,
}

pub(crate) fn discover(cwd: &Path) -> Result<Option<CargoScope>> {
    if !has_ancestor_manifest(cwd)? {
        return Ok(None);
    }

    let output = Command::new("cargo")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
            "--locked",
        ])
        .current_dir(cwd)
        .output()
        .with_context(|| format!("failed to start Cargo metadata in {}", cwd.display()))?;

    if !output.status.success() {
        return Err(anyhow!(
            "Cargo metadata failed in {} with {}: {}",
            cwd.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let metadata: Metadata =
        serde_json::from_slice(&output.stdout).context("failed to parse Cargo metadata JSON")?;
    let packages_by_id: BTreeMap<&str, &Package> = metadata
        .packages
        .iter()
        .map(|package| (package.id.as_str(), package))
        .collect();

    let mut member_roots = BTreeSet::new();
    let mut test_files = BTreeSet::new();
    let mut members = Vec::new();
    let default_ids: BTreeSet<_> = metadata.workspace_default_members.into_iter().collect();
    let mut default_members = BTreeSet::new();
    for member_id in metadata.workspace_members {
        let package = packages_by_id.get(member_id.as_str()).with_context(|| {
            format!("Cargo metadata workspace member {member_id:?} has no resolved package")
        })?;
        let member_root = package
            .manifest_path
            .parent()
            .ok_or_else(|| {
                anyhow!(
                    "Cargo package manifest has no parent: {}",
                    package.manifest_path.display()
                )
            })?
            .to_path_buf();
        member_roots.insert(member_root);
        if default_ids.contains(&package.id) {
            default_members.insert(package.name.clone());
        }
        members.push((*package).clone());

        for target in &package.targets {
            if target.kind.iter().any(|kind| kind == "test") {
                test_files.insert(target.src_path.clone());
            }
        }
    }

    Ok(Some(CargoScope {
        workspace_root: metadata.workspace_root,
        target_directory: metadata.target_directory,
        member_roots,
        test_files,
        packages: members,
        default_members,
    }))
}

fn has_ancestor_manifest(cwd: &Path) -> Result<bool> {
    for directory in cwd.ancestors() {
        if has_manifest(directory)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn has_manifest(directory: &Path) -> Result<bool> {
    let manifest = directory.join("Cargo.toml");
    match fs::metadata(&manifest) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to inspect Cargo manifest path {}",
                manifest.display()
            )
        }),
    }
}
