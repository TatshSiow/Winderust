# Restructuring acceptance review before M9

Use these 24 scenarios to review the M8 migration independently of the dependency count.
Each row identifies a test filter, script or historical experiment.
Attach the combined revision, build, results, skipped cases and outstanding observations to the review.
Use the [development checks](development.md) and keep [performance certification](performance.md) separate.

Run product filters with `cargo test --locked --bin winderust FILTER`. For an ignored native test,
append `-- --ignored --nocapture --test-threads=1`. Use disposable targets, check actual state
before and after, and never run competing writers. Preserve the trace of any unresolved ownership.

## Process List and architectural enforcement

| ID | Evidence | Review requirement or gap |
| --- | --- | --- |
| D1 | [Sampling tests](../src/runtime/observations/process_list/tests.rs) and `thread_discovery_is_lazy_and_retries_only_in_a_new_operation` | Hidden columns add zero reads. Reuse Efficiency Mode, share one verified property open per eligible row for five fields and discover threads once per refresh. Check native costs separately. |
| D2 | `priority_columns_skip_unknown_or_denied_sessions_and_reused_pids`, `guard_changes_only_invalidate_samples_that_requested_gpu_priority`, `all_priority_columns_share_one_open_per_row_and_isolate_failed_reads` | Discard stale responses after permission changes. Check that a failed display read leaves independent values and automation failure counts intact. |
| D3 | [Grouped sorting](../src/ui/process_list/live.rs) under `priority_columns_show_verified_groups_and_sort_expanded_members` | Mixed threads, inaccessible members, missing values last, PID ties and child order in both directions. Synthetic rows cannot establish native access. |
| D4 | `live_priority_columns_match_immediate_action` (ignored) and `host_tray_visibility_pauses_and_resumes_one_worker` (default suite) | Set `WINDERUST_GPU_TEST_PID` to a stable disposable process. Repeat all seven readings before and after migration. Check independent live confirmation and actual tray transitions. |
| W1 | [Checker tests](../scripts/architecture/src/tests.rs) filtered by `w1_` and [compiler trials](physical-architecture.md) | Allow a Desktop query. Reject controller imports, re-exports and setter references. Record Rust diagnostics separately because same-crate native references can still compile. Never invoke invalid writers. |
| W2 | [Release package selection](../scripts/check_release_package.ps1) and [package fixtures](../scripts/architecture/src/packages/tests.rs) | Check reordered, absent and ambiguous roots, illegal or optional edges, missing roots, lint inheritance and safety comments. Verify product identity, resources, locales and executable modes in default, benchmark, smoke and combined builds. |
| W3 | [Pilot display-only extension](https://github.com/TatshSiow/Winderust/pull/66) | Repeat the six-file “Background work” / “In progress” mock experiment in English and Traditional Chinese on the final candidate. Toggle hidden → shown → hidden, count reads and inspect the diff for unrelated edits, controllers, workers or schedule changes. |
| W4 | [Checker tests](../scripts/architecture/src/tests.rs) filtered by `w4_` and [checkpoint fixtures](../scripts/architecture/tests/baseline.ps1) | Reject extra callers, swaps, indirect cycles and duplicate owners. Retire a finding and reject its return, including after a failed CI rerun. Check every configuration. |

## Selection and visibility

[Observation diagnostics](../scripts/architecture/observations.ps1) collect the S1 and V1 traces,
including the separate healthy core-parking check. Compare recorded calls as well as final state.

| ID | Evidence | Review requirement or gap |
| --- | --- | --- |
| S1 | `by_running_app_session_recovery_traces_adaptive_candidates` and `overlay_changes_only_the_selected_slot_and_restores_the_previous_source` | Read session once per pass. Pause on loss, refresh before resuming, exclude the exact winner and avoid reapplying parking floors. The two fixtures exercise separate paths. |
| S2 | [Scheduler](../src/runtime/automation/refresh_plan/tests.rs) under `failed_running_app_selection_has_one_bounded_retry_and_keeps_cleanup_deadlines` | Verify bounded retry through repeated unknown observations, no repeated release and retained cleanup deadlines. Repeat shutdown during the outage as well as disable. |
| S3 | [By Running App](../src/features/power_plan_control/by_running_app.rs) under `earlier_uncertainty_defers_only_identifiable_candidates_and_preserves_the_power_winner` | Keep the later verified winner and unrelated targets. Resolve the earlier selector, then check that absence or disable clears the exclusion. |
| S4 | `matching_labels_do_not_preserve_a_replaced_process_or_an_old_session`, `adaptive_engine_waits_for_source_dependent_running_app_exclusions`, `stop_tree_intent_and_failed_preflight_do_not_prove_running_app_loss` | Replay battery rule reordering. Run ignored `native_stop_tree_rechecks_the_selected_generation_after_confirmed_exit` for both due and pending deadlines. A stale catalog cannot confirm loss. |
| V1 | [Visibility fixtures](../src/runtime/automation/tests/visibility_baseline.rs) under `trace_shared_visibility_after_owner_path_lookup_recovers` | Enumerate once. Protect both direct owners, retry only B, retain A and replace the cached negative sibling result. |
| V2 | `observed_generation_change_discards_early_owner_evidence`, `only_stable_path_results_for_the_exact_instance_can_cross_passes`, `focus_passes_match_full_visibility_as_owners_and_processes_change` | Compare with full classification through same-name paths, missing or changed creation times and reordered rows. |
| V3 | `priority_window_capture_is_lazy_and_fails_closed_for_reuse` and `partial_window_paths_retry_once_per_consumer_and_never_become_history` | Distinguish disabled, failed, empty and unreadable observations for each consumer. Keep PID protection and bound unresolved lookups to one per owner per consumer. |
| V4 | `recovered_visibility_drives_cpu_and_trim_across_focus_changes` and [history tests](../src/runtime/observations/priority_windows/tests.rs) | Keep partial evidence out of history. Compare owner, sibling, descendant, CPU tier and trim outcomes through path changes and sole-owner focus. Recheck ambiguous path comparisons. |

## Policy, command delivery, lifecycle and recovery

| ID | Evidence | Review requirement or gap |
| --- | --- | --- |
| P1 | [Decision replay](../scripts/architecture/compare_power_plan.ps1), `same_guid_transfer_holds_for_missing_sources_until_yield_disable_or_ac_pause` and `pending_focus_handoff_waits_for_a_confirmed_pid_change_then_restores_once` | Compare source pairs, missing inputs and PID changes. Trace acquire, hold, handoff and restoration with one baseline. Replay uses a fake platform. |
| P2 | `both_withdrawal_orders_` in [suspension](../src/control/suspension.rs) and [native priority](../src/runtime/automation/tests/priority_control_native.rs), plus `zone_generation_orders_background_first_and_preserves_handoff_baselines` | Run the ignored priority case separately. Check both withdrawal orders, immediate handoff, retry and overlapping claims. Verify ordered writes and no early thaw. |
| T1 | [Settings tests](../src/application/settings/tests.rs), `pending_auto_exclusion_patch_` and `sleep_prevention_rearms_only_the_changed_rule_after_many_saves` | Check live fields across save, cancel, failed persistence, import, stale patches and more than four transitions. Preserve disable and prevent false rearming. |
| T2 | `process_control_command_queue_is_bounded_and_drained_on_shutdown`, `shutdown_rejects_a_command_already_taken_from_the_queue` and ignored `native_bulk_trim_completes_once_with_an_automatic_deadline_due` | Check 32 accepted commands, explicit overflow on the next, one terminal reply per accepted command including Stop and no duplicate trim. Queue and native fixtures run separately. |
| L1 | [Worker tests](../src/runtime/automation/tests.rs) including `worker_exit_commit_yields_to_a_concurrent_request_generation`, `stalled_windows_watcher_must_exit_before_replacement`, `shutdown_retains_terminal_worker_results` and [Host finish tests](../src/main.rs) filtered by `recovery_client_finish_` | Recheck admission, delayed callbacks, poison, panic, repeated shutdown and helper ordering. A timeout leaves termination unconfirmed. Source ordering checks alone cannot prove a complete worker pass. |
| L2 | [Capture lifecycle](../src/application/interrupt_timing.rs) under `cancellation_does_not_finish_a_capture_before_the_worker_replies` and `a_disconnected_worker_is_not_confirmed_cleanup` | Channels simulate cancellation and delayed cleanup. Elevated exit during capture, timeout, restart, mismatched lease, failed retry, retained report and duplicate ownership remain live Windows checks. |
| R1 | `priority_release_after_failed_begin_requires_confirmed_helper_exit_and_fresh_value`, `failed_joint_readback_keeps_unconfirmed_ownership_and_the_journal` and [transport tests](../src/backend/crash_recovery/tests.rs) under `blocked_write_times_out_and_late_ack_cannot_acknowledge_another_command` | Record native value and journal obligation separately before and after Begin, apply, verification and Commit. A transport timeout alone does not prove the exact post-send, pre-acknowledgement failure point. |
| R2 | [Subprocess suite](../tests/recovery_smoke.rs) via `cargo test --locked --features recovery-smoke --test recovery_smoke`, plus `joint_withdrawal_respects_an_external_priority_change` | Verify exit, PID reuse, external changes and loss of parent or helper for each mechanism. The dual-loss fixture expects residual priority on the surviving target. |

## Independent fixes awaiting combined verification

Keep the following checks separate from M8-only evidence. After each integration, rerun the affected
rows on the actual merged revision and attach the corresponding results.

- T1 and L1. Check `parked_exclusion_save_backs_off_on_one_worker_and_recovers`, `parked_exclusion_save_defers_load_repair_until_persisted_revision_changes` and `parked_exclusion_save_ignores_late_suppression_after_session_end` for unattended persistence and shutdown.
- T1 and P2. Check `restore_changed_backup_requires_a_fresh_review`, `adjacent_queued_remove_twice_preserves_the_next_executable` and `adjacent_tcp_stays_with_its_original_rule` for stale restore intent and adjacent rule identity.
- L2. Check `cleanup_queries_then_stops_only_the_exact_verified_session`, `cleanup_does_not_issue_a_stop_for_missing_unreadable_or_changed_sessions`, `recovery_leaves_a_missing_or_replaced_lease_untouched` and `startup_retries_a_failed_stop_and_clears_only_after_confirmation` before repeating elevated cleanup.
