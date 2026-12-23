use super::*;

fn fixture(src: &str) -> Index {
    Index::parse(&Files::from([
        ("src/main.rs".into(), src.into()),
        ("build.rs".into(), String::new()),
        ("tests/recovery_smoke.rs".into(), String::new()),
    ]))
}

fn graph(src: &str) -> Graph {
    Graph::scan(&fixture(src))
}

#[test]
fn model_cannot_inherit_or_hide_os_access_behind_imports() {
    let dirty = graph(
        r#"
        mod config {
            use std::{fs as disk, process::Command as Run, time::SystemTime as Clock};
            fn validate() {
                std::env::current_exe();
                disk::read("settings.toml");
                Run::new("powercfg");
                std::thread::available_parallelism();
                std::net::TcpListener::bind("127.0.0.1:0");
                std::io::Error::last_os_error();
                Clock::now();
            }
            #[cfg(test)]
            fn test_only() {
                use std::env::var as lookup;
                lookup("PATH");
            }
            #[cfg(feature="recovery-smoke")]
            fn smoke() { windows_sys::Win32::System::Threading::GetCurrentProcessId(); }
        }
        "#,
    );
    let failures = dirty.regressions(&dirty);
    for id in [
        "default\tmodel\tnative\tconfig#validate\tstd::env::current_exe",
        "default\tmodel\tnative\tconfig#validate\tstd::fs::read",
        "default\tmodel\tnative\tconfig#validate\tstd::process::Command::new",
        "default\tmodel\tnative\tconfig#validate\tstd::thread::available_parallelism",
        "default\tmodel\tnative\tconfig#validate\tstd::net::TcpListener::bind",
        "default\tmodel\tnative\tconfig#validate\tstd::io::Error::last_os_error",
        "default\tmodel\tnative\tconfig#validate\tstd::time::SystemTime::now",
        "test\tmodel\tnative\tconfig#test_only\tstd::env::var",
        "feature=recovery-smoke\tmodel\tnative\tconfig#smoke\twindows_sys::Win32::System::Threading::GetCurrentProcessId",
    ] {
        assert!(dirty.violations.contains_key(id), "{id}");
        assert!(failures.iter().any(|failure| failure.ends_with(id)), "{id}");
    }
    assert!(graph("mod config {}").regressions(&dirty).is_empty());
}

#[test]
fn model_filesystem_checks_require_a_resolved_path_receiver() {
    let dirty = graph(
        r#"
        mod config {
            use std::path::{Path as P, PathBuf};
            fn check(path: &P, name: &str) {
                path.is_file();
                P::new("a").exists();
                let owned = PathBuf::from("b");
                owned.canonicalize();
                path.join(name).exists();
                owned.join("subdir").join(name).is_dir();
                let joined = P::new("c").join(name);
                joined.metadata();
            }
        }
        "#,
    );
    for symbol in [
        "Path::is_file",
        "Path::exists",
        "PathBuf::canonicalize",
        "PathBuf::exists",
        "PathBuf::is_dir",
        "PathBuf::metadata",
    ] {
        assert!(dirty.violations.contains_key(&format!(
            "default\tmodel\tnative\tconfig#check\tstd::path::{symbol}"
        )));
    }
    let clean = graph(
        r#"
        mod config {
            use std::{path::Path, time::{Duration, Instant}};
            struct Catalog;
            fn inspect(path: &Path, end: Instant, data: &Catalog) {
                path.file_name();
                Path::new("x").join("y").file_name();
                data.exists();
                data.join("key").exists();
                end.checked_sub(Duration::from_secs(1));
                let _ = std::net::Ipv4Addr::LOCALHOST;
                let _ = std::env::consts::OS;
            }
            mod storage { fn load() { std::fs::read("settings.toml"); } }
        }
        mod action_log {
            struct ActionLog;
            impl ActionLog { fn record() { std::time::Instant::now(); } }
        }
        "#,
    );
    assert!(clean.regressions(&Graph::default()).is_empty());
}

#[test]
fn w1_desktop_query_passes_but_direct_controller_and_native_writes_fail() {
    let clean = graph(
        "mod application { pub fn read() {} } mod ui { fn show(){ crate::application::read(); } }",
    );
    assert!(clean.violations.is_empty());
    assert!(clean.edges.contains_key(&("desktop".into(), "app".into())));
    for (source,denied) in [
        ("mod control { pub fn write() {} } mod ui { fn show(){ crate::control::write(); } }","control::write"),
        ("mod ui { use windows_sys::Win32::System::Threading::SetPriorityClass as set; fn show(){ unsafe { set(0,0); } } }","SetPriorityClass"),
    ] {
        let errors=graph(source).regressions(&clean);
        assert!(errors.iter().any(|s| s.contains("desktop")&&s.contains("show")&&s.contains(denied)),"{errors:?}");
    }
}

// Compile the rejected examples against real bindings, without running any native operation.
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../fixtures/native_wildcards.rs"]
mod native_wildcards;

#[test]
fn w1_native_wildcards_cannot_hide_unqualified_acquisition() {
    let scan = graph(include_str!("../fixtures/native_wildcards.rs"));
    for caller in [
        "desktop\tnative\tui#module",
        "app\tnative\tapplication#bypass",
    ] {
        assert!(
            scan.violations.keys().any(|id| id.contains(caller)
                && id.ends_with("windows_sys::Win32::System::Threading::*")),
            "{:?}",
            scan.violations
        );
    }
    let grouped =
        graph("mod ui { use windows::Win32::{System::Threading::*, Foundation::HANDLE}; }");
    assert!(grouped
        .violations
        .keys()
        .any(|id| id.ends_with("windows::Win32::System::Threading::*")));
    let allowed = graph(
        "mod ui { use super::*; use windows_sys::Win32::System::Threading::GetCurrentProcessId; }",
    );
    assert!(allowed.violations.is_empty());
}

#[test]
fn desktop_and_application_cannot_open_native_process_or_thread_handles() {
    let scan = graph(
        r#"
        mod application {
            use windows_sys::Win32::System::Threading::OpenProcess as acquire;
            fn bypass() { let _ = acquire; }
        }
        mod ui { fn bypass() { let _ = windows_sys::Win32::System::Threading::OpenThread; } }
        mod platform { mod windows { mod process {
            fn acquire() { let _ = windows_sys::Win32::System::Threading::OpenProcess; }
        } } }
    "#,
    );
    for (caller, api) in [
        ("application#bypass", "OpenProcess"),
        ("ui#bypass", "OpenThread"),
    ] {
        assert!(scan
            .violations
            .keys()
            .any(|key| key.contains(caller) && key.ends_with(api)));
    }
    assert!(!scan
        .violations
        .keys()
        .any(|key| key.contains("process#acquire")));
}

#[test]
fn smoke_driver_cannot_borrow_the_fixture_writer_boundary() {
    let index = Index::parse(&Files::from([
        ("src/main.rs".into(), String::new()),
        ("build.rs".into(), String::new()),
        (
            "tests/recovery_smoke.rs".into(),
            r#"
            mod fixture_control {
                fn cleanup() { let _ = windows_sys::Win32::System::Threading::TerminateProcess; }
            }
            fn driver() { let _ = windows_sys::Win32::System::Threading::TerminateProcess; }
            mod fixture_control_extra {
                fn seed() { let _ = windows_sys::Win32::System::Threading::SetProcessDefaultCpuSets; }
            }
            "#.into(),
        ),
    ]));
    let errors = Graph::scan(&index).regressions(&Graph::default());
    for name in ["driver", "seed"] {
        assert!(
            errors
                .iter()
                .any(|e| e.contains("host") && e.contains(name)),
            "{errors:?}"
        );
    }
    assert!(!errors.iter().any(|e| e.contains("cleanup")), "{errors:?}");
}

#[test]
fn recovery_mutations_are_private_to_control() {
    let scan = graph(
        r#"
        mod backend { pub mod crash_recovery {
            pub fn record_power_plan_change(_: &str, _: &str) {}
            pub fn forget_power_plan_changes() {}
            pub fn recovery_commands_blocked() -> bool { false }
            pub struct DeferredRecoveryIntent;
            impl DeferredRecoveryIntent { pub fn resolve(&mut self, _: bool) {} }
        } }
        use backend::crash_recovery;
        fn host() { crash_recovery::forget_power_plan_changes(); }
        mod runtime {
            use crate::backend::crash_recovery as recovery;
            fn begin() { recovery::record_power_plan_change("before", "after"); }
            fn finish(intent: &mut recovery::DeferredRecoveryIntent) { intent.resolve(true); }
            fn blocked() -> bool { recovery::recovery_commands_blocked() }
        }
        mod control {
            fn release() { crate::crash_recovery::forget_power_plan_changes(); }
        }
        "#,
    );
    for (caller, symbol) in [
        ("host\tcontrol\t#host", "forget_power_plan_changes"),
        (
            "runtime\tcontrol\truntime#begin",
            "record_power_plan_change",
        ),
        (
            "runtime\tcontrol\truntime#finish",
            "DeferredRecoveryIntent::resolve",
        ),
    ] {
        let id = format!("default\t{caller}\tbackend::crash_recovery::{symbol}");
        assert!(
            scan.violations.contains_key(&id),
            "{id}: {:?}",
            scan.references
        );
    }
    assert!(!scan
        .violations
        .keys()
        .any(|id| id.contains("#blocked") || id.contains("#release")));
}

#[test]
fn tcp_statistics_enrollment_is_a_control_write_even_through_an_alias() {
    for setter in ["SetPerTcpConnectionEStats", "SetPerTcp6ConnectionEStats"] {
        let scan = graph(&format!(
            r#"
            mod platform {{ mod windows {{
                mod tcp_activity {{
                    use windows_sys::Win32::NetworkManagement::IpHelper::{setter} as enable;
                    fn read() {{ let _ = enable; }}
                }}
                mod tcp_statistics {{
                    fn enroll() {{ let _ = windows_sys::Win32::NetworkManagement::IpHelper::{setter}; }}
                }}
            }} }}
        "#
        ));
        assert!(scan.violations.keys().any(|key| key
            .contains("winread\tnative\tplatform::windows::tcp_activity#read")
            && key.ends_with(setter)));
        assert!(!scan
            .violations
            .keys()
            .any(|key| key.contains("tcp_statistics#enroll")));
    }
}

#[test]
fn w1_follows_grouped_imports_reexports_and_relative_aliases() {
    let scan = graph(
        r#"
        mod control { pub mod process { pub struct Owner; } }
        mod application { pub use crate::control::{process::{Owner as Readout}}; }
        mod ui {
            use super::application as view;
            #[cfg(feature="runtime-benchmark")]
            fn example(){ let _ = view::Readout; }
            #[cfg(test)] mod tests { use super::*; fn check() { let _ = view::Readout; } }
        }
    "#,
    );
    for (config, name) in [
        ("feature=runtime-benchmark", "ui#example"),
        ("test", "ui::tests#check"),
    ] {
        let key = format!("{config}\tdesktop\tcontrol\t{name}\tcontrol::process::Owner");
        assert!(scan.violations.contains_key(&key), "{:?}", scan.violations);
    }
}

#[test]
fn w1_follows_wildcard_reexports_to_the_writer() {
    let fixture = graph(
        "mod control {pub fn write() {}} mod application {pub use crate::control::*;}
        mod ui {fn bypass() {crate::application::write();}}",
    );
    assert!(fixture
        .violations
        .keys()
        .any(|key| key.ends_with("ui#bypass\tcontrol::write")));
}

#[test]
fn w4_historical_checkpoints_cannot_grant_exceptions_to_the_zero_gate() {
    let retired = graph(
        r#"
        mod control { pub fn write() {} }
        mod ui {
            #[cfg(test)]
            pub use crate::control::write;
            #[cfg(feature = "runtime-benchmark")]
            fn preview() { crate::control::write(); }
        }
        "#,
    );
    assert!(retired.regressions(&retired).is_empty());
    let errors = retired.check_candidate(&retired);
    for guard in ["test", "feature=runtime-benchmark"] {
        assert!(
            errors
                .iter()
                .any(|e| e.contains(guard) && e.contains("control::write")),
            "{errors:?}"
        );
    }
    let cycle = graph(
        "mod application { use crate::runtime::R; }
         mod runtime { use crate::config::S; pub struct R; }
         mod config { use crate::application; pub struct S; }",
    );
    assert!(cycle.regressions(&cycle).is_empty());
    assert!(cycle
        .check_candidate(&cycle)
        .iter()
        .any(|e| e.contains("new mutual dependency")));
    assert!(graph("mod ui {}").check_candidate(&retired).is_empty());
}

#[test]
fn w4_another_caller_or_an_equal_count_swap_fails_and_removal_is_permanent() {
    let scan = |body: &str| {
        graph(&format!(
            "mod control {{pub fn write(){{}}}} mod ui {{use crate::control::write; {body}}}"
        ))
    };
    let known = scan("fn old(){write() }");
    let more = scan("fn old(){write()} fn new(){write()}");
    let swap = scan("fn new(){write()}");
    let less = scan("");
    assert_eq!(known.violations.len(), swap.violations.len());
    for candidate in [&more, &swap] {
        let errors = candidate.regressions(&known);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("ui#new"));
    }
    assert!(less.regressions(&known).is_empty());
    assert!(known.regressions(&less)[0].contains("ui#old"));
}

#[test]
fn w4_an_allowed_edge_cannot_close_an_indirect_cycle() {
    let change = |extra: &str| {
        graph(&format!("mod application {{ {extra} }} mod runtime {{ use crate::config::S; pub struct R; }} mod config {{ use crate::application; pub struct S; }}"))
    };
    let base = change("");
    let candidate = change("use crate::runtime::R;");
    assert_eq!(candidate.violations, base.violations);
    let failures = candidate.regressions(&base);
    assert!(
        failures
            .iter()
            .any(|s| s.contains("new mutual dependency") && s.contains("app\tmodel")),
        "{failures:?}"
    );
}

#[test]
fn w4_resource_owner_must_be_unique_and_in_the_expected_module() {
    let check = |extra: &str| {
        let index = fixture(&format!(
            "mod runtime {{ mod automation {{pub struct RuntimeCore;}} }} {extra}"
        ));
        let mut scan = Graph::scan(&index);
        scan.check_owners(&index, &[("RuntimeCore", "runtime::automation")]);
        scan
    };
    let clean = check("");
    assert!(clean.errors.is_empty());
    let errors = check("mod ui {struct RuntimeCore;}").regressions(&clean);
    assert!(errors.iter().any(|e| e.contains("single RuntimeCore")));
}

#[test]
fn w4_inherited_field_access_does_not_authorize_extra_calls() {
    let scan = |body: &str| {
        graph(&format!(
            "mod runtime {{pub struct RuntimeHandle;}} mod ui {{
        use crate::runtime::RuntimeHandle;
        struct Workspace {{runtime: Arc<RuntimeHandle>}}
        impl Workspace {{fn old(&self) {{ self.runtime.clear(); }} {body} }}
    }}"
        ))
    };
    let old = scan("");
    let candidate = scan("fn another(&self){ self.runtime.clear(); }");
    assert!(candidate
        .regressions(&old)
        .iter()
        .any(|e| e.contains("another") && e.contains("RuntimeHandle::clear")));
    let borrowed = scan("fn another(&self){ let runtime = &self.runtime; runtime.clear(); }");
    assert_eq!(borrowed.violations, candidate.violations);
    let inferred = scan("fn another(&self){ let runtime: _ = &self.runtime; runtime.clear(); }");
    assert_eq!(inferred.violations, candidate.violations);
    let cloned =
        scan("fn another(&self){ let runtime = Arc::clone(&self.runtime); runtime.clear(); }");
    assert_eq!(cloned.violations, candidate.violations);
    let shadowed = scan("fn unrelated(&self){ let runtime = &self.runtime; { let runtime = Vec::new(); runtime.clear(); } }");
    assert!(shadowed.regressions(&old).is_empty());
    let once = graph("mod control {} mod ui { fn f(){ crate::control::set(); } }");
    let twice =
        graph("mod control {} mod ui { fn f(){ crate::control::set(); crate::control::set(); } }");
    assert_eq!(twice.regressions(&once).len(), 1);
}

#[test]
fn w4_inherited_parameter_types_do_not_authorize_new_method_calls() {
    let scan = |function: &str, method: &str| {
        graph(&format!(
            r#"
            mod runtime {{ pub struct RuntimeHandle; }}
            mod application {{ pub use crate::runtime::RuntimeHandle as Handle; }}
            mod ui {{
                use super::application::Handle;
                fn show(handle: &Handle) {{ {function} }}
                struct Page;
                impl Page {{
                    fn act(&self, handle: &mut std::sync::Arc<crate::runtime::RuntimeHandle>) {{ {method} }}
                }}
            }}
        "#
        ))
    };
    let base = scan("handle.status();", "");
    let changed = scan(
        "handle.status(); let h = &handle; h.clear();",
        "let h = Arc::clone(handle); h.shutdown();",
    );
    let errors = changed.regressions(&base);
    assert_eq!(errors.len(), 2, "{errors:?}");
    for (caller, method) in [("show", "clear"), ("Page::act", "shutdown")] {
        let call = format!("desktop\truntime\tui#{caller}\truntime::RuntimeHandle::{method}");
        assert!(errors.iter().any(|e| e.contains(&call)), "{errors:?}");
    }
    let repeated = scan("handle.status(); (*handle).status();", "");
    assert_eq!(repeated.regressions(&base).len(), 1);
    let shadowed = scan(
        "fn nested(handle: Vec<u8>) { handle.clear(); }
         { let handle = Vec::new(); handle.clear(); }
         let _ = |handle| handle.clear();
         match None { Some(handle) => handle.clear(), None => handle.status() }",
        "",
    );
    assert!(shadowed.violations.keys().eq(base.violations.keys()));
}

#[test]
fn w4_destructuring_and_weak_handles_cannot_hide_new_calls() {
    let scan = |body: &str| {
        graph(&format!(
            "mod runtime {{ pub struct RuntimeHandle; }}
             mod ui {{
                 use crate::runtime::RuntimeHandle;
                 fn show(h: Option<&RuntimeHandle>, arc: Arc<RuntimeHandle>,
                         weak: Weak<RuntimeHandle>, pair: (&RuntimeHandle, bool)) {{
                     {body}
                 }}
             }}"
        ))
    };
    let base = scan("");
    let calls = scan(
        "if let Some(h) = h { h.trim(); }
         if let (Some(h), Some(path)) = (h, Some(1)) { h.suspend(path); }
         let (item, _) = pair;
         item.resume();
         let session = Arc::downgrade(&arc);
         let callback = move || {
             if let Some(h) = session.upgrade() { h.end(); }
         };
         let Some(live) = Weak::upgrade(&weak) else { return };
         live.stop();
         match h { Some(x) if x.active() => x.clear(), _ => () }",
    );
    let errors = calls.regressions(&base);
    let expected = [
        "trim", "suspend", "resume", "end", "stop", "active", "clear",
    ];
    assert_eq!(errors.len(), expected.len(), "{errors:?}");
    for method in expected {
        let key = format!("default\tdesktop\truntime\tui#show\truntime::RuntimeHandle::{method}");
        assert!(errors.iter().any(|e| e.contains(&key)), "{errors:?}");
    }
    let unrelated = scan(
        "h.is_none(); weak.strong_count();
         if let (Some(mut other), Some(_)) = (Some(String::new()), h) { other.clear(); }",
    );
    assert!(unrelated.regressions(&base).is_empty());
}

#[test]
fn w4_conditional_shadowing_preserves_the_outer_receiver() {
    let scan = |body: &str| {
        graph(&format!(
            "mod runtime {{ pub struct RuntimeHandle; }}
             mod ui {{ fn show(h: &crate::runtime::RuntimeHandle) {{ {body} }} }}"
        ))
    };
    for (bindings, config) in [
        ("#[cfg(test)] let mut h = String::new();", "not(test)"),
        (
            r#"#[cfg(feature="runtime-benchmark")] let mut h = String::new();"#,
            "not(feature=runtime-benchmark)",
        ),
        (
            "let alias = h; let mut h = String::new(); #[cfg(test)] let h = alias;",
            "test",
        ),
    ] {
        let changed = scan(&format!("{bindings} h.clear();"));
        let errors = changed.regressions(&scan(bindings));
        assert_eq!(errors.len(), 1, "{errors:?}");
        let key = format!("{config}\tdesktop\truntime\tui#show\truntime::RuntimeHandle::clear");
        assert!(errors[0].contains(&key), "{errors:?}");
    }
}

#[test]
fn w4_guarded_expressions_and_match_arms_cannot_promote_test_access() {
    for body in [
        "#[cfg(test)] return crate::control::write();",
        "match flag { #[cfg(test)] true => crate::control::write(), _ => () }",
        "#[cfg(test)] match flag { true => crate::control::write(), _ => () }",
        "#[cfg(test)] while flag { crate::control::write(); }",
        "#[cfg(test)] (crate::control::write());",
        "#[cfg(test)] assert_eq!(crate::control::write(), ());",
    ] {
        let scan = |body: &str| {
            graph(&format!(
                "mod control {{pub fn write() {{}}}} mod ui {{fn show(flag: bool) {{ {body} }} }}"
            ))
        };
        let base = scan(body);
        let change = scan(&body.replace("#[cfg(test)]", ""));
        let key = "desktop\tcontrol\tui#show\tcontrol::write";
        assert!(base.violations.contains_key(&format!("test\t{key}")));
        for (build, edges) in base.builds() {
            assert_eq!(
                edges.contains(&("desktop".into(), "control".into())),
                build.ends_with("+test")
            );
        }
        let errors = change.regressions(&base);
        assert!(
            errors
                .iter()
                .any(|e| e.contains(&format!("default\t{key}"))),
            "{errors:?}"
        );
    }
}

#[test]
fn match_arm_configuration_applies_to_guard_and_body_only() {
    let scan = graph(
        r#"
        mod runtime { pub struct Handle; }
        mod ui {
            #[cfg(feature="runtime-benchmark")]
            fn show(h: &crate::runtime::Handle) {
                match () {
                    #[cfg(test)] _ if h.active() => return h.write(),
                    _ => h.read(),
                }
                h.close();
            }
        }
    "#,
    );
    for (method, guard) in [
        ("active", "+test"),
        ("write", "+test"),
        ("read", ""),
        ("close", ""),
    ] {
        let key = format!("feature=runtime-benchmark{guard}\tdesktop\truntime\tui#show\truntime::Handle::{method}");
        assert!(scan.violations.contains_key(&key), "{key}");
    }
}

#[test]
fn mixed_files_and_exclusive_configurations_keep_their_own_edges() {
    let scan=graph("mod action_log { struct ActionLog; impl ActionLog {fn f(){crate::control::set();}} }
        mod control {#[cfg(test)] use crate::runtime;} mod runtime {#[cfg(not(test))] use crate::control;}");
    assert!(scan
        .edges
        .contains_key(&("runtime".into(), "control".into())));
    assert!(!scan.edges.contains_key(&("model".into(), "control".into())));
    // Only the normal configuration has a runtime-to-control use here.
    let split=graph("mod control {#[cfg(test)] use crate::runtime;} mod runtime {#[cfg(not(test))] use crate::control;}");
    assert!(split.cycles().is_empty());
}

#[test]
#[should_panic(expected = "ambiguous import")]
fn conflicting_aliases_cannot_overwrite_a_conditional_reference() {
    graph(
        "mod application{} mod control{} mod ui {
        #[cfg(test)] use crate::application as gateway;
        #[cfg(not(test))] use crate::control as gateway;
    }",
    );
}

#[test]
#[should_panic(expected = "unmapped Rust sources")]
fn unlisted_sources_cannot_disappear_from_the_graph() {
    Index::parse(&Files::from([
        ("src/main.rs".into(), String::new()),
        ("src/hidden.rs".into(), String::new()),
        ("build.rs".into(), String::new()),
        ("tests/recovery_smoke.rs".into(), String::new()),
    ]));
}
