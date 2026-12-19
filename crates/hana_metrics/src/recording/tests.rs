//! Private-state assertions for registration, quality, smoothing and temporal evidence.
#![allow(
    clippy::expect_used,
    reason = "tests stop when valid fixtures or diagnostics are absent"
)]

use std::cell::Cell;
use std::error::Error;
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use bevy_app::App;
use bevy_app::Update;
use bevy_diagnostic::DiagnosticPath;
use bevy_diagnostic::DiagnosticsPlugin;
use bevy_diagnostic::DiagnosticsStore;
use bevy_ecs::world::World;

use super::FilterState;
use super::MetricRegistry;
use super::RetainedObservation;
use crate::Counter;
use crate::CounterUnit;
use crate::Freshness;
use crate::Gauge;
use crate::GaugeSemantics;
use crate::ManualRunClock;
use crate::MeasurementCadence;
use crate::MeasurementError;
use crate::MetricDefinition;
use crate::MetricDescriptor;
use crate::MetricNumber;
use crate::MetricQuality;
use crate::MetricSelection;
use crate::MetricSeries;
use crate::MetricStatistic;
use crate::MetricUnit;
use crate::MetricsPlugin;
use crate::ObservationExtent;
use crate::RunOffset;
use crate::SampleWindow;
use crate::SmoothingPolicy;
use crate::TimingSpan;
use crate::register_metric;
use crate::subscribe_metrics;
use crate::test_support;

#[test]
fn recording_invalid_registration_leaves_no_partial_diagnostic_or_demand() {
    let mut app = test_support::metrics_app();
    register_metric(&mut app, test_support::gauge_definition("test/existing"))
        .expect("existing metric");
    let before = test_support::diagnostic_paths(&app);
    for invalid in [
        test_support::gauge_definition("one_segment"),
        test_support::gauge_definition("test//level"),
        test_support::gauge_definition("test/Uppercase"),
        test_support::gauge_definition("test/123"),
        MetricDefinition::<Gauge>::new(
            test_support::path("test/zero_cadence"),
            "Invalid cadence",
            MetricUnit::Count,
            MeasurementCadence::Interval(Duration::ZERO),
            Freshness::CompletedEvent,
            GaugeSemantics::Level,
        ),
    ] {
        assert!(register_metric(&mut app, invalid).is_err());
        assert_eq!(test_support::diagnostic_paths(&app), before);
        assert_eq!(
            descriptor(app.world(), &test_support::path("test/existing"))
                .expect("existing descriptor survives rejected registration")
                .label(),
            "Level"
        );
    }
    for rejected in [
        "one_segment",
        "test//level",
        "test/Uppercase",
        "test/123",
        "test/zero_cadence",
    ] {
        assert!(
            descriptor(app.world(), &test_support::path(rejected)).is_none(),
            "failed registration inserted descriptor {rejected}"
        );
    }
    let rejected = "test/zero_cadence";
    assert!(subscribe_metrics(app.world_mut(), &[test_support::latest(rejected)]).is_err());
    assert!(
        register_metric(&mut app, test_support::gauge_definition(rejected)).is_ok(),
        "failed registration reserved {rejected}"
    );
}

#[test]
fn recording_duplicate_registration_keeps_original_history_and_recorder() {
    let mut app = test_support::metrics_app();
    let recorder = register_metric(&mut app, test_support::gauge_definition("test/level"))
        .expect("first registration");
    let _subscription = subscribe_metrics(app.world_mut(), &[test_support::retained("test/level")])
        .expect("subscribe to the original metric");
    app.update();
    recorder.record_with(|| 3.0);
    app.update();
    let before = test_support::diagnostic_paths(&app);

    assert!(register_metric(&mut app, test_support::gauge_definition("test/level")).is_err());
    assert!(
        register_metric(
            &mut app,
            MetricDefinition::<Counter>::new(
                test_support::path("test/level"),
                "Replacement",
                CounterUnit::Bytes
            ),
        )
        .is_err()
    );
    assert_eq!(test_support::diagnostic_paths(&app), before);
    let original =
        descriptor(app.world(), &test_support::path("test/level")).expect("original descriptor");
    assert_eq!(original.label(), "Level");
    assert_eq!(original.unit(), MetricUnit::Count);
    assert_eq!(original.kind(), crate::MetricKindName::Gauge);
    assert_eq!(test_support::values(&app, "test/level"), [3.0]);
    recorder.record_with(|| 9.0);
    app.update();
    assert_eq!(test_support::values(&app, "test/level"), [3.0, 9.0]);
}

#[test]
fn recording_fixed_alpha_seeds_smooths_repeated_times_and_resets_after_stale_gap() {
    let mut app = test_support::metrics_app();
    let recorder = register_metric(
        &mut app,
        MetricDefinition::<TimingSpan>::new(
            test_support::path("test/work"),
            "Work",
            Freshness::CompletedEvent,
        )
        .with_smoothing(
            SmoothingPolicy::fixed_alpha(0.2, Duration::from_secs(5))
                .expect("frame collector smoothing policy"),
        ),
    )
    .expect("smoothed span");
    let _subscription = subscribe_metrics(
        app.world_mut(),
        &[MetricSelection {
            path:      test_support::path("test/work"),
            statistic: MetricStatistic::Smoothed,
        }],
    )
    .expect("subscribe to declared smoothing");
    app.update();

    // Expected milliseconds use the compatibility frame collector's fixed 0.2 weight.
    for (gap, millis, expected) in [
        (Duration::ZERO, 10, 10.0),
        (Duration::ZERO, 30, 14.0),
        (Duration::from_secs(5), 20, 15.2),
        (Duration::from_secs(5) + Duration::from_nanos(1), 3, 3.0),
    ] {
        app.world().resource::<ManualRunClock>().advance(gap);
        recorder.record_duration_with(|| Duration::from_millis(millis));
        app.update();
        let smoothed = smoothed(app.world(), &test_support::path("test/work"))
            .expect("accepted span seeds the smoothing state");
        assert!(
            smoothed.mul_add(1000.0, -expected).abs() < 0.000_01,
            "expected {expected} ms, got {} ms",
            smoothed * 1000.0
        );
    }
}

#[test]
fn recording_time_based_smoothing_uses_elapsed_time_and_reseeds_on_new_epoch() {
    let mut app = test_support::metrics_app();
    let recorder = register_metric(
        &mut app,
        test_support::gauge_definition("test/level").with_smoothing(
            SmoothingPolicy::time_based(Duration::from_secs(1), Duration::from_secs(5))
                .expect("time-based policy"),
        ),
    )
    .expect("smoothed gauge");
    let selection = MetricSelection {
        path:      test_support::path("test/level"),
        statistic: MetricStatistic::Smoothed,
    };
    let subscription = subscribe_metrics(app.world_mut(), std::slice::from_ref(&selection))
        .expect("subscribe to declared smoothing");
    app.update();
    recorder.record_with(|| 10.0);
    app.update();
    app.world()
        .resource::<ManualRunClock>()
        .advance(Duration::from_secs(1));
    recorder.record_with(|| 30.0);
    app.update();
    let expected = 30.0 - 20.0 / std::f64::consts::E;
    let smoothed = smoothed(app.world(), &test_support::path("test/level"))
        .expect("time-based smoothing result");
    assert!((smoothed - expected).abs() < 1e-12);
    recorder.record_with(|| 99.0);
    app.update();
    let repeated_time = self::smoothed(app.world(), &test_support::path("test/level"))
        .expect("repeated-time smoothing result");
    assert!((repeated_time - expected).abs() < 1e-12);

    drop(subscription);
    app.update();
    let _reactivated = subscribe_metrics(app.world_mut(), &[selection]).expect("new epoch");
    app.update();
    recorder.record_with(|| 4.0);
    app.update();
    let reseeded = self::smoothed(app.world(), &test_support::path("test/level"))
        .expect("new epoch seeds smoothing");
    assert!((reseeded - 4.0).abs() < 1e-12);
}

#[test]
fn recording_measured_spans_keep_endpoints_and_duration_only_spans_are_completion_only()
-> Result<(), Box<dyn Error>> {
    let mut app = test_support::metrics_app();
    let recorder = register_metric(
        &mut app,
        MetricDefinition::<TimingSpan>::new(
            test_support::path("test/work"),
            "Work",
            Freshness::CompletedEvent,
        ),
    )
    .expect("timing span");
    let _subscription = subscribe_metrics(app.world_mut(), &[test_support::retained("test/work")])
        .expect("retain completed spans");
    app.update();
    let clock = app.world().resource::<ManualRunClock>().clone();
    clock.advance(Duration::from_secs(2));
    let calls = Cell::new(0);
    let result = recorder.measure(|| {
        calls.set(calls.get() + 1);
        clock.advance(Duration::from_millis(25));
        String::from("completed")
    });
    assert_eq!(result, "completed");
    assert_eq!(calls.get(), 1);
    recorder.record_duration_with(|| Duration::from_millis(7));
    recorder.measure(|| ());
    app.update();

    let retained = retained_samples(app.world(), &test_support::path("test/work"));
    assert_eq!(retained.len(), 3);
    let end = RunOffset::new(Duration::from_millis(2025));
    let ObservationExtent::Interval(span) = retained[0].extent else {
        return Err("missing measured span".into());
    };
    assert_eq!(span.start().duration(), Duration::from_secs(2));
    assert_eq!(span.end(), end);
    assert_eq!(span.duration(), Duration::from_millis(25));
    assert_eq!(retained[1].extent, ObservationExtent::CompletionOnly(end));
    let ObservationExtent::Interval(equal) = retained[2].extent else {
        return Err("missing zero duration span".into());
    };
    assert_eq!(equal.start(), end);
    assert_eq!(equal.end(), end);
    assert_eq!(equal.duration(), Duration::ZERO);
    assert_eq!(test_support::values(&app, "test/work"), [0.025, 0.007, 0.0]);
    Ok(())
}

#[test]
fn recording_concurrent_producers_preserve_append_order_across_drains() {
    for (separate_drains, advance, expected) in [
        (false, Duration::from_secs(1), [1, 2, 2]),
        (true, Duration::from_secs(1), [1, 2, 2]),
        (true, Duration::ZERO, [1, 1, 1]),
    ] {
        let mut app = test_support::metrics_app();
        let recorder =
            register_metric(&mut app, test_support::gauge_definition("test/level")).expect("gauge");
        let _subscription =
            subscribe_metrics(app.world_mut(), &[test_support::retained("test/level")])
                .expect("retain levels");
        app.update();
        let clock = app.world().resource::<ManualRunClock>().clone();
        let (paused, ready) = std::sync::mpsc::channel();
        let other = recorder.clone();
        std::thread::scope(|scope| {
            let (resume, proceed) = std::sync::mpsc::channel();
            scope.spawn(move || {
                super::metric_recorder::BEFORE_APPEND.set(Some(Box::new(move || {
                    paused.send(()).expect("signal pause");
                    proceed.recv().expect("resume producer");
                })));
                other.record_with(|| 2.0);
            });
            ready.recv().expect("producer paused");
            clock.advance(Duration::from_secs(1));
            recorder.record_with(|| 1.0);
            if separate_drains {
                app.update();
                assert_eq!(test_support::values(&app, "test/level"), [1.0]);
            }
            clock.advance(advance);
            resume.send(()).expect("release producer");
        });
        recorder.record_with(|| 3.0);
        app.update();
        let samples = retained_samples(app.world(), &test_support::path("test/level"));
        assert_eq!(
            samples
                .iter()
                .map(|s| s.extent.end().duration().as_secs())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            samples.iter().map(|s| s.number).collect::<Vec<_>>(),
            [
                MetricNumber::Scalar(1.0),
                MetricNumber::Scalar(2.0),
                MetricNumber::Scalar(3.0)
            ]
        );
        assert_eq!(test_support::values(&app, "test/level"), [1.0, 2.0, 3.0]);
    }
}

#[test]
fn recording_release_drains_once_and_late_spans_miss_the_new_activation() {
    for unwind in [false, true] {
        let mut app = test_support::metrics_app();
        let selection = test_support::retained("test/work");
        let recorder = register_metric(
            &mut app,
            MetricDefinition::<TimingSpan>::new(
                selection.path.clone(),
                "Work",
                Freshness::CompletedEvent,
            ),
        )
        .expect("span");
        let mut subscription = Some(
            subscribe_metrics(app.world_mut(), std::slice::from_ref(&selection))
                .expect("subscribe"),
        );
        app.update();
        recorder.record_duration_with(|| Duration::from_secs(1));
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            recorder.measure(|| {
                drop(subscription.take());
                app.update();
                subscription = Some(
                    subscribe_metrics(app.world_mut(), std::slice::from_ref(&selection))
                        .expect("reactivate"),
                );
                app.update();
                recorder.record_duration_with(|| Duration::from_secs(2));
                if unwind {
                    std::panic::resume_unwind(Box::new(()));
                }
            });
        }));
        assert_eq!(result.is_err(), unwind);
        app.update();
        assert_eq!(test_support::values(&app, "test/work"), [1.0, 2.0]);
        assert_eq!(retained_samples(app.world(), &selection.path).len(), 1);
        assert_eq!(
            quality(app.world(), &selection.path),
            Some(MetricQuality::Complete)
        );
        let aborted = std::panic::catch_unwind(|| {
            recorder.measure(|| std::panic::resume_unwind(Box::new(())))
        });
        assert!(aborted.is_err());
        app.update();
        assert_eq!(
            quality(app.world(), &selection.path),
            Some(MetricQuality::Incomplete {
                invalid_samples: 1,
                first_failure:   MeasurementError::Aborted,
            })
        );
        assert_eq!(test_support::values(&app, "test/work"), [1.0, 2.0]);
    }
}

#[test]
fn recording_manual_advance_overflow_preserves_the_last_reading() {
    let app = test_support::metrics_app();
    let manual = app.world().resource::<ManualRunClock>();
    let clock = app.world().resource::<super::ObservationClock>();
    manual.advance(Duration::from_secs(2));
    let before = clock.read();
    assert!(std::panic::catch_unwind(|| manual.advance(Duration::MAX)).is_err());
    assert_eq!(clock.read().instant, before.instant);
    assert_eq!(clock.now(), before.offset);
    manual.advance(Duration::from_secs(1));
    assert_eq!(clock.now().duration(), Duration::from_secs(3));
}

#[test]
fn recording_increment_total_restarts_in_each_observation_epoch() {
    let mut app = test_support::metrics_app();
    let recorder = register_metric(
        &mut app,
        MetricDefinition::<Counter>::new(
            test_support::path("test/increments"),
            "Events",
            CounterUnit::Count,
        ),
    )
    .expect("increment counter");
    let subscription =
        subscribe_metrics(app.world_mut(), &[test_support::latest("test/increments")])
            .expect("first observation epoch");
    app.update();
    recorder.increment_with(|| 13);
    recorder.increment_with(|| 7);
    app.update();
    let previous = retained_samples(app.world(), &test_support::path("test/increments"));
    assert_eq!(previous.len(), 1);
    assert_eq!(previous[0].number, MetricNumber::Count(20));

    drop(subscription);
    app.update();
    let _reactivated =
        subscribe_metrics(app.world_mut(), &[test_support::latest("test/increments")])
            .expect("second observation epoch");
    app.update();
    assert_eq!(
        retained_samples(app.world(), &test_support::path("test/increments")),
        [] as [RetainedObservation; 0]
    );
    recorder.increment_with(|| 3);
    app.update();
    let current = retained_samples(app.world(), &test_support::path("test/increments"));
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].number, MetricNumber::Count(3));
    assert_ne!(current[0].epoch, previous[0].epoch);
    assert_eq!(
        quality(app.world(), &test_support::path("test/increments")),
        Some(MetricQuality::Complete)
    );
}

#[test]
fn recording_unit_alpha_stays_finite_for_opposite_extreme_values() {
    let mut app = test_support::metrics_app();
    let recorder = register_metric(
        &mut app,
        test_support::gauge_definition("test/level").with_smoothing(
            SmoothingPolicy::fixed_alpha(1.0, Duration::from_secs(5)).expect("unit alpha"),
        ),
    )
    .expect("smoothed gauge");
    let _subscription = subscribe_metrics(
        app.world_mut(),
        &[MetricSelection {
            path:      test_support::path("test/level"),
            statistic: MetricStatistic::Smoothed,
        }],
    )
    .expect("observe the configured filter");
    app.update();
    for value in [f64::MAX, -f64::MAX] {
        recorder.record_with(|| value);
        app.update();
        let filtered =
            smoothed(app.world(), &test_support::path("test/level")).expect("filter value");
        assert!(filtered.is_finite());
        assert_eq!(filtered.to_bits(), value.to_bits());
    }
    assert_eq!(
        quality(app.world(), &test_support::path("test/level")),
        Some(MetricQuality::Complete)
    );
}

#[test]
fn recording_registration_without_service_does_not_add_a_diagnostic() {
    let mut app = App::new();
    app.add_plugins(DiagnosticsPlugin);
    let before = test_support::diagnostic_paths(&app);
    assert!(register_metric(&mut app, test_support::gauge_definition("test/level")).is_err());
    assert_eq!(test_support::diagnostic_paths(&app), before);
    assert!(
        app.world()
            .resource::<DiagnosticsStore>()
            .get(&test_support::path("test/level"))
            .is_none()
    );

    app.insert_resource(ManualRunClock::default())
        .add_plugins(MetricsPlugin);
    assert!(register_metric(&mut app, test_support::gauge_definition("test/level")).is_ok());
}

#[test]
fn recording_dormant_recorders_skip_all_value_closures_and_measure_work_once() {
    let mut app = test_support::metrics_app();
    let gauge =
        register_metric(&mut app, test_support::gauge_definition("test/level")).expect("gauge");
    let increments = register_metric(
        &mut app,
        MetricDefinition::<Counter>::new(
            test_support::path("test/increments"),
            "Increments",
            CounterUnit::Count,
        ),
    )
    .expect("increment counter");
    let span = register_metric(
        &mut app,
        MetricDefinition::<TimingSpan>::new(
            test_support::path("test/work"),
            "Work",
            Freshness::CompletedEvent,
        ),
    )
    .expect("timing span");
    let value_calls = Cell::new(0);
    let work_calls = Cell::new(0);
    for _ in 0..2 {
        gauge.record_with(|| {
            value_calls.set(value_calls.get() + 1);
            5.0
        });
        increments.increment_with(|| {
            value_calls.set(value_calls.get() + 1);
            5
        });
        span.record_duration_with(|| {
            value_calls.set(value_calls.get() + 1);
            Duration::from_millis(7)
        });
        let result = span.measure(|| {
            work_calls.set(work_calls.get() + 1);
            String::from("application result")
        });
        assert_eq!(result, "application result");
        app.update();
    }
    assert_eq!(value_calls.get(), 0);
    assert_eq!(work_calls.get(), 2);
    for metric in ["test/level", "test/increments", "test/work"] {
        assert_eq!(test_support::values(&app, metric), [] as [f64; 0]);
    }
}

#[test]
fn recording_repeated_samples_in_one_update_keep_values_and_source_timestamps()
-> Result<(), Box<dyn Error>> {
    let mut app = test_support::metrics_app();
    let recorder =
        register_metric(&mut app, test_support::gauge_definition("test/level")).expect("gauge");
    let anchor = register_metric(&mut app, test_support::gauge_definition("test/anchor"))
        .expect("clock anchor");
    let window = SampleWindow::Trailing {
        duration: Duration::from_millis(5005),
        capacity: test_support::nonzero(8),
    };
    let subscription = subscribe_metrics(
        app.world_mut(),
        &[
            test_support::window_selection("test/level", window),
            test_support::latest("test/anchor"),
        ],
    )
    .expect("subscribe to both metrics");
    app.update();
    anchor.record_with(|| 1.0);
    app.update();
    let origin = app
        .world()
        .resource::<DiagnosticsStore>()
        .get(&test_support::path("test/anchor"))
        .expect("anchor diagnostic")
        .measurement()
        .expect("anchor sample")
        .time;
    app.add_systems(Update, move |world: &mut World| {
        world
            .resource_mut::<ManualRunClock>()
            .advance(Duration::from_millis(1));
        recorder.record_with(|| 1.25);
        world
            .resource_mut::<ManualRunClock>()
            .advance(Duration::from_millis(2));
        recorder.record_with(|| 3.5);
        world
            .resource_mut::<ManualRunClock>()
            .advance(Duration::from_millis(5));
        recorder.record_with(|| 8.75);
        // Make drain time distinct from every observation time.
        world
            .resource_mut::<ManualRunClock>()
            .advance(Duration::from_secs(5));
    });
    app.update();

    let store = app.world().resource::<DiagnosticsStore>();
    let samples = store
        .get(&test_support::path("test/level"))
        .expect("gauge diagnostic")
        .measurements()
        .collect::<Vec<_>>();
    assert_eq!(samples.len(), 3, "append ingest must not coalesce a path");
    let retained = retained_samples(app.world(), &test_support::path("test/level"));
    assert_eq!(retained.len(), samples.len());
    for (record, (sample, (offset_ms, value))) in
        retained
            .iter()
            .zip(samples.iter().zip([(1, 1.25_f64), (3, 3.5), (8, 8.75)]))
    {
        assert_eq!(
            record.extent.end().duration(),
            sample.time.duration_since(origin)
        );
        assert_eq!(sample.value.to_bits(), value.to_bits());
        assert_eq!(
            sample.time.duration_since(origin),
            Duration::from_millis(offset_ms)
        );
    }
    // At 5008 ms the lower boundary is 3 ms. Only the last sample remains.
    let MetricSeries::Stale { last, age } =
        test_support::series(&mut app, &subscription, "test/level", &window)?
    else {
        return Err("expected a stale series after the delayed drain".into());
    };
    assert_eq!(age, Duration::from_secs(5));
    assert_eq!(last.samples, retained[2..]);
    Ok(())
}

fn descriptor<'world>(
    world: &'world World,
    path: &DiagnosticPath,
) -> Option<&'world MetricDescriptor> {
    world
        .resource::<MetricRegistry>()
        .entries
        .get(path)
        .map(|entry| &entry.descriptor)
}

fn quality(world: &World, path: &DiagnosticPath) -> Option<MetricQuality> {
    Some(
        world
            .resource::<MetricRegistry>()
            .entries
            .get(path)?
            .source
            .quality,
    )
}

fn retained_samples(world: &World, path: &DiagnosticPath) -> Vec<RetainedObservation> {
    let entry = world
        .resource::<MetricRegistry>()
        .entries
        .get(path)
        .expect("registered metric");
    entry.source.retained.iter().copied().collect()
}

fn smoothed(world: &World, path: &DiagnosticPath) -> Option<f64> {
    match &world
        .resource::<MetricRegistry>()
        .entries
        .get(path)?
        .source
        .smoothing
    {
        FilterState::Unseeded => None,
        FilterState::Seeded { value, .. } => Some(*value),
    }
}
