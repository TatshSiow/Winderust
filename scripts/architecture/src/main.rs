//! Compare the working tree to the reviewed commit using the same ownership map.
mod packages;
mod policy;
mod source;
#[cfg(test)]
mod tests;

use source::{Files, Index};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::Path,
};

type Edge = (String, String);
type Edges = BTreeSet<Edge>;

// Product configurations on Windows. A new conditional needs an explicit
// decision rather than silently including or dropping its dependencies.
fn active(guard: &str, test: bool, bench: bool, smoke: bool) -> bool {
    guard.split('+').all(|part| match part {
        "default" | "windows" => true,
        "test" | "all(test,not(miri))" => test,
        "feature=runtime-benchmark" => bench,
        "feature=recovery-smoke" | "all(windows,feature=recovery-smoke)" => smoke,
        "any(test,feature=runtime-benchmark)" => test || bench,
        _ if part.starts_with("not(") && part.ends_with(')') => {
            !active(&part[4..part.len() - 1], test, bench, smoke)
        }
        _ => panic!("unmapped configuration {part}"),
    })
}

#[derive(Default)]
struct Graph {
    edges: BTreeMap<Edge, usize>,
    roots: Edges,
    violations: BTreeMap<String, Vec<String>>,
    // Track each configuration separately so tests cannot mask production cycles.
    configurations: BTreeMap<String, Edges>,
    references: Vec<String>,
    errors: BTreeSet<String>,
}

fn mutual(edges: &Edges) -> Edges {
    let mut reach = edges.clone();
    for via in edges.iter().map(|(a, _)| a).collect::<BTreeSet<_>>() {
        let mut extra = Vec::new();
        for (a, _) in reach.iter().filter(|(_, b)| b == via) {
            for (_, b) in reach.iter().filter(|(a, _)| a == via) {
                if a != b {
                    extra.push((a.clone(), b.clone()))
                }
            }
        }
        reach.extend(extra);
    }
    reach
        .iter()
        .filter(|(a, b)| a < b && reach.contains(&(b.clone(), a.clone())))
        .cloned()
        .collect()
}

fn root(module: &str) -> &str {
    module.split("::").next().unwrap()
}
fn family(path: &str) -> Option<&str> {
    let name = path.strip_prefix("features::")?.split("::").next()?;
    matches!(
        name,
        "advanced_controls"
            | "cpu_control"
            | "priority_control"
            | "power_plan_control"
            | "watchdog"
    )
    .then_some(name)
}

impl Graph {
    fn scan(index: &Index) -> Self {
        let mut graph = Self::default();
        for module in &index.modules {
            policy::owner(module);
        }
        for r in &index.uses {
            let Some(path) = index.resolve(r) else {
                continue;
            };
            if path.is_empty() {
                continue;
            }
            let from = if r.module.is_empty() {
                "host"
            } else {
                policy::owner(&format!(
                    "{}::{}",
                    r.module,
                    r.caller.split('<').next().unwrap()
                ))
            };
            let source = root(&r.module);
            let target = root(&path);
            let to = match target {
                "cpui" | "cpui_test" | "rfd" => "UI-library",
                "windows_sys" | "windows" | "winreg" => "native",
                "std" if from == "model" && policy::model_os_access(&path) => "native",
                "std" | "core" => continue,
                _ if index.modules.contains(target) => policy::owner(&path),
                _ if r.path.starts_with("crate::") || r.path.starts_with("super::") => "host",
                _ => continue,
            };
            let internal = !matches!(to, "native" | "UI-library");
            let cross_family =
                matches!((family(&r.module),family(&path)),(Some(a),Some(b)) if a!=b);
            let forbidden = match to {
                "native" => {
                    // External glob contents are unavailable to the source scanner.
                    r.wildcard
                        || matches!(from, "model" | "policy" | "observe")
                        || (matches!(from, "app" | "desktop")
                            && matches!(
                                path.rsplit("::").next(),
                                Some("OpenProcess" | "OpenThread")
                            ))
                        || (from != "control" && policy::managed_writer(&path))
                }
                "UI-library" => from != "desktop" && from != "host",
                "control" if from != "control" && policy::recovery_mutation(&path) => true,
                _ => !policy::allowed(from, to) || cross_family,
            };
            if internal
                && !source.is_empty()
                && !target.is_empty()
                && source != target
                && index.modules.contains(target)
            {
                graph.roots.insert((source.into(), target.into()));
            }
            if internal && from != to {
                let edge = (from.to_owned(), to.to_owned());
                *graph.edges.entry(edge.clone()).or_default() += 1;
                graph
                    .configurations
                    .entry(r.config.clone())
                    .or_default()
                    .insert(edge);
            }
            if from == to && !forbidden {
                continue;
            }
            let caller = format!("{}#{}", r.module, r.caller);
            let location = format!("{}:{}", r.file, r.line);
            let path = if r.wildcard && to == "native" {
                format!("{path}::*")
            } else {
                path
            };
            let id = format!("{}\t{from}\t{to}\t{caller}\t{path}", r.config);
            // Compare historical trees normally, but never grandfather direct model I/O.
            if from == "model" && to == "native" {
                graph
                    .errors
                    .insert(format!("model OS access {location} {id}"));
            }
            if forbidden {
                graph
                    .violations
                    .entry(id.clone())
                    .or_default()
                    .push(location.clone());
            }
            graph
                .references
                .push(format!("{id}\t{location}\t{forbidden}"));
        }
        graph
    }

    fn check_owners(&mut self, index: &Index, owners: &[(&str, &str)]) {
        for (name, home) in owners {
            let actual = index.owners.get(*name).map_or(&[][..], Vec::as_slice);
            if actual != [*home] {
                self.errors.insert(format!(
                    "expected a single {name} in {home}, found {actual:?}"
                ));
            }
        }
    }

    fn builds(&self) -> Vec<(String, Edges)> {
        let mut builds = Vec::new();
        for (features, bench, smoke) in [
            ("default", false, false),
            ("runtime-benchmark", true, false),
            ("recovery-smoke", false, true),
            ("all-features", true, true),
        ] {
            for test in [false, true] {
                let name = if test {
                    format!("{features}+test")
                } else {
                    features.into()
                };
                let edges = self
                    .configurations
                    .iter()
                    .filter(|(guard, _)| active(guard, test, bench, smoke))
                    .flat_map(|(_, edges)| edges.iter().cloned())
                    .collect();
                builds.push((name, edges));
            }
        }
        builds
    }

    fn cycles(&self) -> BTreeSet<String> {
        self.builds()
            .into_iter()
            .flat_map(|(build, edges)| {
                mutual(&edges)
                    .into_iter()
                    .map(move |(a, b)| format!("{build}\t{a}\t{b}"))
            })
            .collect()
    }

    fn check_candidate(&self, reviewed: &Graph) -> Vec<String> {
        // A historical checkpoint can tighten the comparison but cannot authorize retired debt.
        let mut failures = self.regressions(&Graph::default());
        failures.extend(self.regressions(reviewed));
        failures
    }

    fn regressions(&self, base: &Graph) -> Vec<String> {
        let mut failures: Vec<_> = self.errors.iter().cloned().collect();
        for (id, lines) in &self.violations {
            let allowed = base.violations.get(id).map_or(0, Vec::len);
            if lines.len() > allowed {
                failures.push(format!(
                    "new violation {} {id} ({} uses, previously {allowed})",
                    lines.join(","),
                    lines.len()
                ));
            }
        }
        for pair in self.cycles().difference(&base.cycles()) {
            failures.push(format!("new mutual dependency {pair}"));
        }
        failures
    }

    fn report(&self, dir: &Path, index: &Index) {
        fs::create_dir_all(dir).unwrap();
        let save = |name: &str, header: &str, rows: Vec<String>| {
            fs::write(dir.join(name), format!("{header}\n{}\n", rows.join("\n"))).unwrap();
        };
        save(
            "components.tsv",
            "caller\ttarget\tuses\tpermitted",
            self.edges
                .iter()
                .map(|((a, b), n)| format!("{a}\t{b}\t{n}\t{}", policy::allowed(a, b)))
                .collect(),
        );
        save(
            "modules.tsv",
            "caller\ttarget",
            self.roots
                .iter()
                .map(|(a, b)| format!("{a}\t{b}"))
                .collect(),
        );
        save(
            "sources.tsv",
            "file\tconfiguration\tcomponent",
            index
                .files
                .iter()
                .map(|(p, (m, c))| format!("{p}\t{c}\t{}", policy::owner(m)))
                .collect(),
        );
        save(
            "cycles.tsv",
            "configuration\tfirst\tsecond",
            self.cycles().into_iter().collect(),
        );
        save(
            "builds.tsv",
            "configuration\tcaller\ttarget",
            self.builds()
                .into_iter()
                .flat_map(|(build, edges)| {
                    edges
                        .into_iter()
                        .map(move |(a, b)| format!("{build}\t{a}\t{b}"))
                })
                .collect(),
        );
        let header = "configuration\towner\ttarget\tcaller\tsymbol\tlocation";
        save(
            "violations.tsv",
            &format!("{header}\tremove_by_milestone"),
            self.violations
                .iter()
                .map(|(id, lines)| {
                    format!(
                        "{id}\t{}\t{}",
                        lines.join(","),
                        policy::milestone(id.split('\t').nth(1).unwrap())
                    )
                })
                .collect(),
        );
        save(
            "references.tsv",
            &format!("{header}\tviolation"),
            self.references.clone(),
        );
        println!(
            "{}: {} Rust files, {} root edges, {} component edges, {} distinct violations",
            dir.display(),
            index.files.len(),
            self.roots.len(),
            self.edges.len(),
            self.violations.len()
        );
    }
}

fn analyze(files: Files, dir: &str) -> Graph {
    let index = Index::parse(&files);
    let mut graph = Graph::scan(&index);
    graph.check_owners(&index, policy::OWNERS);
    graph.report(&Path::new("target/architecture").join(dir), &index);
    graph
}

fn main() {
    if let Err(error) = packages::check(Path::new(".")) {
        eprintln!("Package check failed: {error}");
        std::process::exit(1);
    }
    let approved = include_str!("../reviewed-base.txt").trim();
    let base = env::args().nth(1).unwrap_or_else(|| approved.to_owned());
    println!("Architecture base {base}");
    let reviewed = analyze(source::reviewed_tree(&base), "base");
    let current = analyze(source::working_tree(Path::new(".")), "current");
    let mut failures = current.check_candidate(&reviewed);
    // Even a caller-supplied comparison or a successful revision cannot expand
    // the approved set. A repair only needs the current tree to pass both checks.
    if base != approved {
        println!("Also checking the approved ceiling {approved}");
        let ceiling = analyze(source::reviewed_tree(approved), "approved");
        failures.extend(current.regressions(&ceiling));
    }
    // An unavailable run might once have retired a use. Its source can only
    // tighten the successful checkpoint, never replace it.
    for commit in env::args().skip(2) {
        println!("Checking additional retirement limit {commit}");
        let tree = source::reviewed_tree(&commit);
        let limit = Graph::scan(&Index::parse(&tree));
        failures.extend(current.regressions(&limit));
    }
    failures.sort();
    failures.dedup();
    for f in &failures {
        eprintln!("{f}")
    }
    if !failures.is_empty() {
        std::process::exit(1)
    }
    println!("No new dependency violations, cycles or duplicate resource owners.");
}
