//! The job worker's gauges (RC-051): the pool's connections, the jobs on each kind of slot, and how long claiming has been paused.

use super::observe_worker;
use opentelemetry::metrics::MeterProvider;
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData};
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, SdkMeterProvider};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use utopia_store::jobs::WorkerGauges;

#[tokio::test]
async fn the_worker_gauges_report_the_pool_the_slots_and_the_pause() {
    let exporter = InMemoryMetricExporter::default();
    let provider = SdkMeterProvider::builder()
        .with_periodic_exporter(exporter.clone())
        .build();
    // Never connected: the gauges read the pool's own counters, which open nothing
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(7)
        .connect_lazy("postgres://utopia@127.0.0.1:1/never")
        .unwrap();
    let gauges = WorkerGauges::default();
    gauges.running.store(3, Ordering::Relaxed);
    gauges.in_lane.store(1, Ordering::Relaxed);
    let since = chrono::Utc::now().timestamp_millis() - 90_000;
    gauges.paused_since_ms.store(since, Ordering::Relaxed);
    let _gauges = observe_worker(&provider.meter("utopia"), &pool, &gauges);

    provider.force_flush().unwrap();

    let points = exported(&exporter);
    let point = |name: &str, label: &str| points.get(&(name.to_string(), label.to_string()));
    assert_eq!(point("utopia.db.pool.connections", "max"), Some(&7.0));
    assert_eq!(point("utopia.db.pool.connections", "open"), Some(&0.0));
    assert_eq!(point("utopia.db.pool.connections", "idle"), Some(&0.0));
    assert_eq!(point("utopia.jobs.worker.running", "regular"), Some(&3.0));
    assert_eq!(
        point("utopia.jobs.worker.running", "no_chat_lane"),
        Some(&1.0)
    );
    let paused = point("utopia.jobs.claiming.paused", "").copied();
    assert!(
        paused.is_some_and(|secs| (90.0..100.0).contains(&secs)),
        "paused for about 90 s, got {paused:?}"
    );
}

#[test]
fn a_worker_that_claims_reports_no_pause() {
    let gauges = WorkerGauges::default();
    assert_eq!(gauges.paused_for(chrono::Utc::now()), None);
}

/// Every exported gauge point by metric name and its one label's value ("" when it has none)
fn exported(exporter: &InMemoryMetricExporter) -> BTreeMap<(String, String), f64> {
    let mut points = BTreeMap::new();
    for resource in exporter.get_finished_metrics().unwrap().iter() {
        for metric in resource.scope_metrics().flat_map(|scope| scope.metrics()) {
            let name = metric.name().to_string();
            match metric.data() {
                AggregatedMetrics::I64(MetricData::Gauge(gauge)) => {
                    for point in gauge.data_points() {
                        let label = point.attributes().next().map(|kv| kv.value.to_string());
                        let key = (name.clone(), label.unwrap_or_default());
                        points.insert(key, point.value() as f64);
                    }
                }
                AggregatedMetrics::F64(MetricData::Gauge(gauge)) => {
                    for point in gauge.data_points() {
                        let label = point.attributes().next().map(|kv| kv.value.to_string());
                        let key = (name.clone(), label.unwrap_or_default());
                        points.insert(key, point.value());
                    }
                }
                _ => {}
            }
        }
    }
    points
}
