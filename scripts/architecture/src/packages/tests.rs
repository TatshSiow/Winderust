use super::*;
use std::{fs, process::Command};

const ROOT: Product = Product {
    manifest: "Cargo.toml",
    owner: "app",
    roots: &[("", "lib", "src/lib.rs")],
};
const CHILD: Product = Product {
    manifest: "child/Cargo.toml",
    owner: "model",
    roots: &[("", "lib", "child/src/lib.rs")],
};
const FORBIDDEN: &[Product] = &[
    Product {
        owner: "model",
        ..ROOT
    },
    Product {
        owner: "app",
        ..CHILD
    },
];

fn cargo(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO"))
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .args(args)
        .output()
        .unwrap()
}

fn workspace(deps: &str, child_deps: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Use the actual product lint policy without its registry dependencies.
    let mut manifest: toml::Table = include_str!("../../../../Cargo.toml").parse().unwrap();
    manifest.retain(|key, _| key == "workspace");
    let workspace = manifest["workspace"].as_table_mut().unwrap();
    workspace.insert("members".into(), vec!["child"].into());
    workspace.insert("exclude".into(), vec!["outside"].into());
    workspace["package"]["version"] = "1.0.0".into();
    let header = toml::to_string(&manifest).unwrap();
    for (path, name, prefix, dependencies) in [
        ("", "parent", header.as_str(), deps),
        ("child", "child", "", child_deps),
    ] {
        let package = root.join(path);
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(package.join("src/lib.rs"), "").unwrap();
        fs::write(
            package.join("Cargo.toml"),
            format!(
                r#"{prefix}
[package]
name = "{name}"
edition = "2021"
version.workspace = true
[lints]
workspace = true
{dependencies}
"#
            ),
        )
        .unwrap();
    }
    fs::create_dir_all(root.join("outside/src")).unwrap();
    fs::write(root.join("outside/src/lib.rs"), "").unwrap();
    fs::write(
        root.join("outside/Cargo.toml"),
        "[package]\nname='outside'\nversion='1.0.0'\nedition='2021'",
    )
    .unwrap();
    let lock = cargo(root, &["generate-lockfile", "--offline"]);
    assert!(lock.status.success(), "{lock:?}");
    dir
}

fn reject(root: &Path, products: &[Product], reason: &str) -> Metadata {
    let data = metadata(root, &["--offline"]).unwrap();
    let error = inspect(root, products, &data).unwrap_err();
    assert!(error.contains(reason), "expected {reason}, got {error}");
    data
}

#[test]
fn dependencies_follow_the_manifest_across_renames_kinds_and_targets() {
    for table in [
        "dependencies",
        "build-dependencies",
        "dev-dependencies",
        "target.'cfg(target_os = \"none\")'.dependencies",
    ] {
        let dir = workspace(
            &format!("[{table}]\nalias = {{ package='child', path='./child' }}"),
            "",
        );
        let root = dir.path();
        let data = reject(root, FORBIDDEN, "forbidden declared");
        let inventory = inspect(root, &[CHILD, ROOT], &data).unwrap();
        assert_eq!(
            inventory.declared,
            Edges::from([(ROOT.manifest.into(), CHILD.manifest.into())])
        );
        assert_eq!(inventory.resolved, inventory.declared, "{table}");
    }
}

#[test]
fn optional_edges_are_checked_before_and_after_activation() {
    let dir = workspace(
        "[dependencies]\nalias = { package='child', path='child', optional=true }",
        "",
    );
    let root = dir.path();
    let data = reject(root, FORBIDDEN, "forbidden declared");
    let default = inspect(root, &[ROOT, CHILD], &data).unwrap();
    assert_eq!(default.declared.len(), 1);
    assert!(default.resolved.is_empty());

    let mut all = metadata(root, &["--offline", "--all-features"]).unwrap();
    assert_eq!(
        inspect(root, &[ROOT, CHILD], &all).unwrap().resolved,
        default.declared
    );
    // Ensure the resolved graph can catch a violation independently.
    for package in &mut all.packages {
        package.dependencies.clear();
    }
    let error = inspect(root, FORBIDDEN, &all).unwrap_err();
    assert!(error.contains("forbidden resolved"), "{error}");
}

#[test]
fn excluded_local_packages_fail_before_and_after_activation() {
    let dir = workspace(
        "[dependencies]\noutside = { path='outside', optional=true }",
        "",
    );
    reject(dir.path(), &[ROOT, CHILD], "unmapped local");

    // A local replacement can appear only in the resolved graph. Exercise
    // that check independently of the declaring package's path field.
    let mut all = metadata(dir.path(), &["--offline", "--all-features"]).unwrap();
    for package in &mut all.packages {
        package.dependencies.clear();
    }
    let error = inspect(dir.path(), &[ROOT, CHILD], &all).unwrap_err();
    assert!(error.contains("unmapped local"), "{error}");
}

#[test]
fn an_allowed_reverse_dev_edge_still_forms_a_package_cycle() {
    let dir = workspace(
        "[dependencies]\nchild = { path='child' }",
        "[dev-dependencies]\nparent = { path='..' }",
    );
    let root = dir.path();
    let peers = [
        Product {
            owner: CHILD.owner,
            ..ROOT
        },
        CHILD,
    ];
    reject(root, &peers, "package cycle");
}

#[test]
fn incomplete_resolution_cannot_hide_package_edges() {
    let dir = workspace("[dependencies]\nchild = { path='child' }", "");
    let mut data = metadata(dir.path(), &["--offline"]).unwrap();
    data.resolve.nodes.pop();
    let error = inspect(dir.path(), &[ROOT, CHILD], &data).unwrap_err();
    assert!(error.contains("incomplete"), "{error}");
}

#[test]
fn unlisted_members_and_source_roots_are_rejected() {
    let dir = workspace("", "");
    let root = dir.path();
    reject(root, &[ROOT], "workspace members");
    fs::create_dir(root.join("child/src/bin")).unwrap();
    fs::write(root.join("child/src/bin/extra.rs"), "fn main() {}").unwrap();
    reject(root, &[ROOT, CHILD], "unmapped target");
}

#[test]
fn copied_versions_and_unrelated_workspace_flags_do_not_prove_inheritance() {
    let dir = workspace("", "");
    let root = dir.path();
    let member = root.join(CHILD.manifest);
    let source = fs::read_to_string(&member).unwrap();
    for (bad, reason) in [
        (
            source.replace("version.workspace = true", "version = '1.0.0'"),
            "workspace version",
        ),
        (
            source.replace("[lints]", "[package.metadata.lints]"),
            "workspace lints",
        ),
    ] {
        fs::write(&member, bad).unwrap();
        reject(root, &[ROOT, CHILD], reason);
    }
}

#[test]
fn inherited_clippy_policy_requires_a_safety_rationale() {
    let dir = workspace("", "");
    let root = dir.path();
    let source = root.join("child/src/lib.rs");
    let args = [
        "clippy",
        "--locked",
        "--offline",
        "-p",
        "child",
        "--",
        "-D",
        "warnings",
    ];
    let missing = "pub fn read(value: &u8) -> u8 {\n    let ptr = std::ptr::from_ref(value);\n    unsafe { *ptr }\n}\n";
    fs::write(&source, missing).unwrap();
    let error = cargo(root, &args);
    assert!(!error.status.success());
    assert!(
        String::from_utf8_lossy(&error.stderr).contains("undocumented_unsafe_blocks"),
        "{error:?}"
    );

    fs::write(
        source,
        missing.replace(
            "unsafe {",
            "// SAFETY: ptr comes from the live shared reference.\n    unsafe {",
        ),
    )
    .unwrap();
    let repaired = cargo(root, &args);
    assert!(repaired.status.success(), "{repaired:?}");
}
