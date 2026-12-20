//! Queued consumer changes reconciled at the service's first boundary.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use bevy_diagnostic::DiagnosticPath;
use bevy_diagnostic::DiagnosticsStore;
use bevy_ecs::prelude::Res;
use bevy_ecs::prelude::ResMut;
use bevy_ecs::prelude::Resource;

use super::ActiveMetricSource;
use super::CounterBaseline;
use super::RetentionCapacity;
use super::SourceKey;
use super::SubscriptionStatus;
use crate::MetricKindName;
use crate::RunOffset;
use crate::recording;
use crate::recording::CounterState;
use crate::recording::DrainMode;
use crate::recording::MetricRegistry;
use crate::recording::ObservationClock;
use crate::recording::RegisteredMetric;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct SubscriptionId(u64);

#[derive(Default, Resource)]
pub(crate) struct DemandLedger {
    pub(super) shared: Arc<DemandChanges>,
    subscriptions:     HashMap<SubscriptionId, ActiveSubscription>,
}

#[derive(Default)]
pub(super) struct DemandChanges {
    changed: AtomicBool,
    next_id: AtomicU64,
    queue:   Mutex<Vec<DemandChange>>,
}

pub(super) struct ActiveSubscription {
    pub(super) paths:      Vec<(DiagnosticPath, RetentionCapacity)>,
    pub(super) status:     Arc<Mutex<SubscriptionStatus>>,
    pub(super) boundaries: super::SubscriptionBoundaries,
}

enum DemandChange {
    Acquire {
        id:           SubscriptionId,
        subscription: ActiveSubscription,
    },
    Release(SubscriptionId),
}

impl DemandChanges {
    pub(super) fn acquire(&self, subscription: ActiveSubscription) -> SubscriptionId {
        let id = SubscriptionId(self.next_id.fetch_add(1, Ordering::Relaxed));
        recording::lock(&self.queue).push(DemandChange::Acquire { id, subscription });
        self.changed.store(true, Ordering::Release);
        id
    }

    pub(super) fn release(&self, id: SubscriptionId) {
        recording::lock(&self.queue).push(DemandChange::Release(id));
        self.changed.store(true, Ordering::Release);
    }
}

pub(crate) fn reconcile(
    mut ledger: ResMut<DemandLedger>,
    mut registry: ResMut<MetricRegistry>,
    mut store: ResMut<DiagnosticsStore>,
    clock: Res<ObservationClock>,
) {
    if !ledger.shared.changed.load(Ordering::Acquire) {
        return;
    }
    let changes = {
        let mut queue = recording::lock(&ledger.shared.queue);
        ledger.shared.changed.store(false, Ordering::Release);
        std::mem::take(&mut *queue)
    };
    let mut touched = apply_changes(&mut ledger, &mut registry, changes);
    touched.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    touched.dedup();
    reconcile_sources(&mut registry, &mut store, &ledger, &clock, touched);
    publish_statuses(&ledger, &registry);
}

fn apply_changes(
    ledger: &mut DemandLedger,
    registry: &mut MetricRegistry,
    changes: Vec<DemandChange>,
) -> Vec<DiagnosticPath> {
    let mut touched = Vec::new();
    for change in changes {
        match change {
            DemandChange::Acquire { id, subscription } => {
                for (path, capacity) in &subscription.paths {
                    if let Some(entry) = registry.entries.get_mut(path) {
                        entry.demands.insert(id, *capacity);
                        touched.push(path.clone());
                    }
                }
                ledger.subscriptions.insert(id, subscription);
            },
            DemandChange::Release(id) => {
                if let Some(subscription) = ledger.subscriptions.remove(&id) {
                    for (path, _) in subscription.paths {
                        if let Some(entry) = registry.entries.get_mut(&path) {
                            entry.demands.remove(&id);
                        }
                        touched.push(path);
                    }
                }
            },
        }
    }
    touched
}

fn reconcile_sources(
    registry: &mut MetricRegistry,
    store: &mut DiagnosticsStore,
    ledger: &DemandLedger,
    clock: &ObservationClock,
    touched: Vec<DiagnosticPath>,
) {
    for path in touched {
        let Some(entry) = registry.entries.get_mut(&path) else {
            continue;
        };
        let was_active = entry.is_active();
        let active = !entry.demands.is_empty();
        if active {
            let capacity = entry
                .demands
                .values()
                .copied()
                .max()
                .unwrap_or_else(RetentionCapacity::latest);
            let at = if was_active {
                let Some(at) = recording::drain_metric(entry, store, DrainMode::Reconcile) else {
                    continue;
                };
                entry.resize_retention(capacity);
                at
            } else {
                let at = clock.now();
                entry.activate(at, capacity);
                at
            };
            establish_boundaries(ledger, entry, at);
        } else if was_active {
            entry.release(store);
        }
        if let Some(diagnostic) = store.get_mut(&path) {
            diagnostic.is_enabled = active;
        }
        if active && !was_active {
            registry.active.push(path);
        } else if !active && was_active {
            registry.active.retain(|active| *active != path);
        }
    }
}

fn establish_boundaries(ledger: &DemandLedger, entry: &RegisteredMetric, at: RunOffset) {
    let path = entry.descriptor.path();
    let owned = &entry.source;
    let baseline = match (entry.descriptor.kind(), &owned.counter) {
        (MetricKindName::Counter, CounterState::Increments(total)) => Some(CounterBaseline {
            total: *total,
            at,
            sequence: owned.sequence,
        }),
        (_, CounterState::Overflowed) | (MetricKindName::Gauge | MetricKindName::TimingSpan, _) => {
            None
        },
    };
    for id in entry.demands.keys() {
        if let Some(subscription) = ledger.subscriptions.get(id) {
            recording::lock(&subscription.boundaries)
                .entry(path.clone())
                .or_insert(super::SubscriptionBoundary {
                    epoch: entry.epoch,
                    effective_at: at,
                    baseline,
                });
        }
    }
}

fn publish_statuses(ledger: &DemandLedger, registry: &MetricRegistry) {
    for subscription in ledger.subscriptions.values() {
        let sources = subscription
            .paths
            .iter()
            .filter_map(|(path, _)| {
                let entry = registry.entries.get(path)?;
                Some(ActiveMetricSource {
                    source:       SourceKey(path.as_str().to_owned()),
                    epoch:        entry.epoch,
                    effective_at: recording::lock(&subscription.boundaries)
                        .get(path)
                        .map_or(entry.effective_at, |boundary| boundary.effective_at),
                })
            })
            .collect();
        *recording::lock(&subscription.status) = SubscriptionStatus::Active { sources };
    }
}
