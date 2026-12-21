use crate::{
    application::AdvancedPowerPlanTuningService,
    control::power_plan_tuning::WindowsAdvancedPowerPlanTuningStore,
};

#[test]
fn windows_tuning_store_rejects_an_invalid_plan_before_reading() {
    use crate::power::tuning::AdvancedPowerPlanTuningError::{ReadPersonality, ReadValues};

    let service = AdvancedPowerPlanTuningService::with_store(WindowsAdvancedPowerPlanTuningStore);
    let invalid = "invalid-replacement-guid";
    assert_eq!(
        service.read_values(invalid),
        Err(ReadValues("Invalid power plan GUID.".into()))
    );
    assert_eq!(
        service.read_personality(invalid),
        Err(ReadPersonality("Invalid power plan GUID.".into()))
    );
}

#[test]
#[ignore = "creates and deletes an inactive Windows power plan copy"]
fn native_energy_preference_round_trip_on_inactive_plan() {
    use crate::platform::windows::{power_plan as windows_power, power_plan_catalog};

    struct TemporaryPlan(String);
    impl Drop for TemporaryPlan {
        fn drop(&mut self) {
            if let Err(error) = windows_power::delete_scheme(&self.0) {
                eprintln!("Could not delete test plan {}: {error}", self.0);
            }
        }
    }

    let service = AdvancedPowerPlanTuningService::with_store(WindowsAdvancedPowerPlanTuningStore);
    let active = power_plan_catalog::active_scheme_guid().unwrap();
    let source = service.read_values(&active).unwrap();
    let fixture = TemporaryPlan(windows_power::duplicate_scheme(&active).unwrap());
    let guid = fixture.0.clone();
    assert_ne!(guid, active);
    windows_power::write_scheme_name(&guid, "Winderust Energy Preference Test").unwrap();
    let baseline = service.read_values(&guid).unwrap();
    let mut requested = baseline.writable();
    for source in [&mut requested.ac, &mut requested.battery] {
        let old = u32::from(
            source
                .energy_performance_preference
                .expect("test requires stored PERFEPP values"),
        );
        source.energy_performance_preference = Some(((old + 1) % 101).try_into().unwrap());
    }
    let outcome = service
        .apply_reviewed_values(&guid, baseline, requested)
        .unwrap();
    assert!(outcome.applied, "{outcome:?}");
    let observed = service.read_values(&guid).unwrap();
    assert_eq!(observed, baseline.with_requested(requested));
    let restored = service
        .apply_reviewed_values(&guid, observed, baseline.writable())
        .unwrap();
    assert!(restored.applied, "{restored:?}");
    assert_eq!(service.read_values(&guid).unwrap(), baseline);
    assert_eq!(power_plan_catalog::active_scheme_guid().unwrap(), active);
    assert_eq!(service.read_values(&active).unwrap(), source);
    drop(fixture);
    assert!(!power_plan_catalog::list_schemes()
        .unwrap()
        .iter()
        .any(|plan| plan.guid == guid));
}
