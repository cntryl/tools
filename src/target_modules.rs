//! Discover source files referenced by a custom Cargo target's modules.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use syn::{punctuated::Punctuated, Expr, Item, Lit, Meta, Token};

pub(crate) fn discover(entry: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut files = BTreeSet::new();
    let directory = entry.parent().context("target source has no parent")?;
    visit_file(entry, directory, &mut files)?;
    Ok(files)
}

fn visit_file(path: &Path, module_dir: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
    let path = path
        .canonicalize()
        .with_context(|| format!("failed to resolve {}", path.display()))?;
    if !files.insert(path.clone()) {
        return Ok(());
    }
    let source =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let syntax =
        syn::parse_file(&source).with_context(|| format!("failed to parse {}", path.display()))?;
    visit_items(&syntax.items, module_dir, files)
}

fn visit_items(items: &[Item], directory: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
    for module in items.iter().filter_map(|item| match item {
        Item::Mod(module) => Some(module),
        _ => None,
    }) {
        let name = module.ident.to_string();
        let mut explicit = Vec::new();
        let mut direct_path = false;
        for attr in &module.attrs {
            collect_paths(&attr.meta, false, &mut explicit, &mut direct_path)?;
        }
        if let Some((_, contents)) = &module.content {
            if !direct_path {
                visit_items(contents, &directory.join(&name), files)?;
            }
            for path in explicit {
                visit_items(contents, &directory.join(path), files)?;
            }
            continue;
        }
        let mut candidates: Vec<_> = explicit
            .into_iter()
            .map(|path| directory.join(path))
            .collect();
        if !direct_path {
            candidates.push(directory.join(format!("{name}.rs")));
            candidates.push(directory.join(&name).join("mod.rs"));
        }
        for path in candidates.into_iter().filter(|path| path.is_file()) {
            let child_dir = if path.file_name().is_some_and(|name| name == "mod.rs") {
                path.parent()
                    .context("module source has no parent")?
                    .to_path_buf()
            } else {
                path.with_extension("")
            };
            visit_file(&path, &child_dir, files)?;
        }
    }
    Ok(())
}

fn collect_paths(
    meta: &Meta,
    conditional: bool,
    paths: &mut Vec<PathBuf>,
    direct: &mut bool,
) -> Result<()> {
    if let Meta::NameValue(value) = meta {
        if value.path.is_ident("path") {
            if let Expr::Lit(value) = &value.value {
                if let Lit::Str(path) = &value.lit {
                    paths.push(PathBuf::from(path.value()));
                    *direct |= !conditional;
                }
            }
        }
    } else if let Meta::List(value) = meta {
        if value.path.is_ident("cfg_attr") {
            let nested = value.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
            for item in nested.iter().skip(1) {
                collect_paths(item, true, paths, direct)?;
            }
        }
    }
    Ok(())
}
