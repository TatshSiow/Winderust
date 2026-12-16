//! Cargo package edges supplement the per-symbol checks inside each package.
use crate::{mutual, policy, source, Edges};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(test)]
mod tests;

pub(super) struct Product {
    manifest: &'static str,
    owner: &'static str,
    pub(super) roots: &'static [(&'static str, &'static str, &'static str)],
}

// The host still contains all components. An extracted member needs its own
// manifest, logical owner and scanned entry points before it can be used.
pub(super) const PRODUCTS: &[Product] = &[Product {
    manifest: "Cargo.toml",
    owner: "host",
    roots: source::ROOTS,
}];

#[derive(Deserialize)]
struct Metadata {
    workspace_members: Vec<String>,
    packages: Vec<Package>,
    resolve: Resolution,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    source: Option<String>,
    manifest_path: PathBuf,
    targets: Vec<Target>,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Target {
    kind: Vec<String>,
    src_path: PathBuf,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    rename: Option<String>,
    path: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Resolution {
    root: String,
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    deps: Vec<Resolved>,
    features: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Resolved {
    name: String,
    pkg: String,
}

fn metadata(root: &Path, flags: &[&str]) -> Result<Metadata, String> {
    // Keep every target and dependency kind. Cargo IDs are opaque, including
    // for renamed dependencies and registry packages replaced by local paths.
    let output = Command::new(env!("CARGO"))
        .current_dir(root)
        .args(["metadata", "--format-version", "1", "--locked"])
        .args(flags)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    serde_json::from_slice(&output.stdout).map_err(|e| format!("Cargo metadata: {e}"))
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn check_member(root: &Path, product: &Product, package: &Package) -> Result<(), String> {
    let name = product.manifest;
    if name != "Cargo.toml" {
        let directory = Path::new(name).parent().unwrap();
        if !directory.starts_with("crates")
            || !product.roots.iter().all(|&(module, _, path)| {
                !module.is_empty()
                    && Path::new(path).starts_with(directory)
                    && policy::owner(module) == product.owner
            })
        {
            return Err(format!("unscanned member or mismatched owner in {name}"));
        }
    }
    let mut expected: BTreeSet<_> = product
        .roots
        .iter()
        .map(|&(_, kind, path)| (vec![kind.to_owned()], root.join(path)))
        .collect();
    for target in &package.targets {
        if !expected.remove(&(target.kind.clone(), canonical(&target.src_path)?)) {
            return Err(format!(
                "unmapped target in {name}: {}",
                target.src_path.display()
            ));
        }
    }
    if !expected.is_empty() {
        return Err(format!("missing targets in {name}: {expected:?}"));
    }

    // Metadata reports the effective version and omits lint inheritance.
    let contents = fs::read_to_string(&package.manifest_path).map_err(|e| e.to_string())?;
    let manifest: toml::Value = toml::from_str(&contents).map_err(|e| format!("{name}: {e}"))?;
    let inherits = |value: Option<&toml::Value>| {
        value
            .and_then(|v| v.get("workspace"))
            .and_then(toml::Value::as_bool)
            == Some(true)
    };
    if !inherits(manifest.get("lints")) {
        return Err(format!("{name} must inherit workspace lints"));
    }
    if !inherits(manifest.get("package").and_then(|p| p.get("version"))) {
        return Err(format!("{name} must inherit the workspace version"));
    }
    if name == "Cargo.toml" {
        let lints = manifest.get("workspace").and_then(|w| w.get("lints"));
        for (group, lint) in [
            ("rust", "unsafe_op_in_unsafe_fn"),
            ("clippy", "undocumented_unsafe_blocks"),
        ] {
            let level = lints
                .and_then(|l| l.get(group))
                .and_then(|g| g.get(lint))
                .and_then(toml::Value::as_str);
            if !matches!(level, Some("warn" | "deny" | "forbid")) {
                return Err(format!("workspace lints must enforce {group}.{lint}"));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
struct Inventory {
    declared: Edges,
    resolved: Edges,
}

fn inspect(root: &Path, products: &[Product], data: &Metadata) -> Result<Inventory, String> {
    let root = canonical(root)?;
    let by_path: BTreeMap<_, _> = products
        .iter()
        .map(|p| (root.join(p.manifest), p))
        .collect();
    let lookup = |manifest: &Path| {
        by_path
            .get(&canonical(manifest)?)
            .copied()
            .ok_or_else(|| format!("unmapped local dependency {}", manifest.display()))
    };
    let members: BTreeSet<_> = data.workspace_members.iter().collect();
    if members.len() != products.len() || !members.contains(&data.resolve.root) {
        return Err("unexpected workspace members or root".into());
    }
    let mut local = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for package in data.packages.iter().filter(|p| p.source.is_none()) {
        let product = lookup(&package.manifest_path)?;
        if !members.contains(&package.id)
            || !seen.insert(product.manifest)
            || (package.id == data.resolve.root) != (product.manifest == "Cargo.toml")
        {
            return Err(format!(
                "unexpected workspace members at {}",
                product.manifest
            ));
        }
        check_member(&root, product, package)?;
        local.insert(&package.id, product);
    }
    if local.len() != products.len() {
        return Err("missing workspace members".into());
    }

    let mut graph = Inventory::default();
    let edge = |kind: &str, from: &Product, to: &Product| {
        if !policy::allowed(from.owner, to.owner) {
            return Err(format!(
                "forbidden {kind} dependency {} ({}) -> {} ({})",
                from.manifest, from.owner, to.manifest, to.owner
            ));
        }
        Ok((from.manifest.to_owned(), to.manifest.to_owned()))
    };
    // Check declarations even when optional dependencies are inactive.
    for package in &data.packages {
        let Some(from) = local.get(&package.id) else {
            continue;
        };
        for dep in &package.dependencies {
            // The source inventory classifies these bindings by their Rust name.
            if let Some(alias) = &dep.rename {
                if matches!(
                    dep.name.as_str(),
                    "windows" | "windows-sys" | "winreg" | "cpui" | "cpui-test" | "rfd"
                ) && alias.replace('-', "_") != dep.name.replace('-', "_")
                {
                    return Err(format!("renamed binding {} in {}", dep.name, from.manifest));
                }
            }
            if let Some(path) = &dep.path {
                let to = lookup(&path.join("Cargo.toml"))?;
                graph.declared.insert(edge("declared", from, to)?);
            }
        }
    }

    let ids: BTreeSet<_> = data.packages.iter().map(|p| &p.id).collect();
    let nodes: BTreeSet<_> = data.resolve.nodes.iter().map(|n| &n.id).collect();
    if ids != nodes || ids.len() != data.packages.len() || nodes.len() != data.resolve.nodes.len() {
        return Err("incomplete or duplicate Cargo resolution".into());
    }
    for node in &data.resolve.nodes {
        for dep in &node.deps {
            if !ids.contains(&dep.pkg) {
                return Err(format!("unresolved dependency {}", dep.pkg));
            }
            if let (Some(from), Some(to)) = (local.get(&node.id), local.get(&dep.pkg)) {
                graph.resolved.insert(edge("resolved", from, to)?);
                if !to
                    .roots
                    .iter()
                    .any(|&(module, kind, _)| kind == "lib" && module == dep.name)
                {
                    return Err(format!(
                        "untracked library binding {} in {}",
                        dep.name, from.manifest
                    ));
                }
            }
        }
    }
    let edges = &graph.declared | &graph.resolved;
    if edges.iter().any(|(a, b)| a == b) || !mutual(&edges).is_empty() {
        return Err(format!("package cycle in {edges:?}"));
    }
    Ok(graph)
}

pub fn check(root: &Path) -> Result<(), String> {
    let mut report = String::from("configuration\tfeatures\tpackages\tmembers\tdeclared_local_edges\tresolved_local_edges\ttargets\n");
    for (name, flags, features) in [
        ("default", &[][..], &[][..]),
        (
            "runtime-benchmark",
            &["--features", "runtime-benchmark"],
            &["runtime-benchmark"],
        ),
        (
            "recovery-smoke",
            &["--features", "recovery-smoke"],
            &["recovery-smoke"],
        ),
        (
            "all-features",
            &["--all-features"],
            &["recovery-smoke", "runtime-benchmark"],
        ),
    ] {
        let data = metadata(root, flags)?;
        let graph = inspect(root, PRODUCTS, &data).map_err(|e| format!("{name}: {e}"))?;
        let node = data
            .resolve
            .nodes
            .iter()
            .find(|n| n.id == data.resolve.root)
            .unwrap();
        if node
            .features
            .iter()
            .map(String::as_str)
            .ne(features.iter().copied())
        {
            return Err(format!(
                "unexpected root features in {name}: {:?}",
                node.features
            ));
        }
        let targets = PRODUCTS
            .iter()
            .flat_map(|p| p.roots.iter().map(|r| r.2))
            .collect::<Vec<_>>();
        report.push_str(&format!(
            "{name}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            features.join(","),
            data.packages.len(),
            data.workspace_members.len(),
            graph.declared.len(),
            graph.resolved.len(),
            targets.join(",")
        ));
    }
    let dir = root.join("target/architecture");
    fs::create_dir_all(&dir)
        .and_then(|_| fs::write(dir.join("packages.tsv"), &report))
        .map_err(|e| e.to_string())?;
    print!("{report}");
    Ok(())
}
