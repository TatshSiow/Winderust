"""Attribute heap requests in the post-#83 Thread Priority fixture only."""
import json
from pathlib import Path


def instrument(dest: Path, source: str) -> str:
    """Patch an extracted archive only. Verify every marker before writing any file."""
    dest = dest.resolve()
    if (dest / ".git").exists() or not (dest / "source.tar").is_file():
        raise ValueError("Expected a disposable catalog export")
    if "static ALLOCS:" not in source or "static BYTES:" not in source:
        raise ValueError("Selection attribution requires the heap fixture")

    stages = []
    patches = {}
    policy = "features/priority_control/thread_priority.rs"
    runtime = "runtime/automation/thread_priority.rs"

    def wrap(file, name, start, end=None):
        path = (dest / "src" / file).resolve()
        if not path.is_relative_to(dest):
            raise ValueError(f"Outside export: {path}")
        if path not in patches:
            patches[path] = path.read_text(encoding="utf-8")
            if "catalog::profile(" in patches[path]:
                raise ValueError(f"Already instrumented: {file}")
        body, marker, tests = patches[path].partition("#[cfg(test)]")
        if body.count(start) != 1:
            raise ValueError(f"Expected one {name} expression in {file}")
        first = body.index(start)
        last = first + len(start)
        if end:
            last = body.index(end, last) + len(end)
        expr = body[first:last]
        call = f"crate::runtime::automation::tests::catalog::profile({len(stages)}, || {expr})"
        patches[path] = body[:first] + call + body[last:] + marker + tests
        stages.append(name)

    wrap(runtime, "selection", "select(\n", "observations,\n        )")
    wrap(policy, "catalog", "observations.processes_with_paths()")
    wrap(policy, "path_utf8", "executable_path.to_str()")
    wrap(policy, "candidate_vec", "targets.push(ThreadPriorityTarget {", "\n        })")
    wrap(policy, "candidate_name", "process.name.clone()")
    wrap(policy, "candidate_path", "path.to_owned()")
    wrap(runtime, "ordered_map", "targets\n            .into_iter()", ".collect::<BTreeMap<_, _>>()")
    wrap(runtime, "target_key", "target_key(&target)")
    # Measure the original allocating expression and the in-place alternative.
    values = (dest / "src/process_values.rs").read_text(encoding="utf-8")
    folds = [expr for expr in ("executable_path_key(path).to_ascii_lowercase()",
                               "key.make_ascii_lowercase()") if expr in values]
    if len(folds) != 1:
        raise ValueError("Expected one recognized process path key implementation")
    wrap("process_values.rs", "key_ascii_fold", folds[0])
    wrap("process_values.rs", "key_normalize", "executable_path_key(path)")
    wrap("config/executable_identity.rs", "key_decode", "path.to_string_lossy()")
    wrap(runtime, "discovery_plan", "thread_discovery_plan(&targets, previous, &self.failure_suppression)")
    wrap(runtime, "active_key_copy", "key.clone()")
    wrap(runtime, "reuse_check", "target.reusable_check(", "\n            )")
    wrap(runtime, "reused_cache", "\n                self.checked.insert(key, checked)")
    wrap(runtime, "verified_cache", "\n                        self.checked.insert(key, checked)")
    wrap(runtime, "claim_name", "target.process_name.clone()")
    wrap(runtime, "claim_path", "PathBuf::from(&target.executable_path)")

    helper = Path(__file__).with_suffix(".rs").read_text(encoding="utf-8")
    for path, text in patches.items():
        path.write_text(text, encoding="utf-8")
    return source + f"\nconst STAGES: &[&str] = &{json.dumps(stages)};\n" + helper
