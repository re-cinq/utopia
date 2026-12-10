use chrono::{DateTime, Utc};
use opentelemetry::metrics::{Counter, Histogram, Meter, MeterProvider, ObservableGauge};
use opentelemetry::trace::TracerProvider;
use opentelemetry::KeyValue;
use opentelemetry_otlp::{MetricExporter, SpanExporter};
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider};
use opentelemetry_sdk::trace::{SdkTracer, SdkTracerProvider};
use opentelemetry_sdk::Resource;
use std::collections::HashMap;
use std::sync::{Arc, RwLock, RwLockReadGuard};
use tracing::Subscriber;
use tracing_opentelemetry::OpenTelemetryLayer;
use tracing_subscriber::registry::LookupSpan;
use utopia_core::AppResult;
use utopia_store::jobs::{QueueDepthRow, WorkerGauges};
use uuid::Uuid;

#[derive(Clone, Default)]
pub struct QueueSnapshot(Arc<RwLock<Vec<QueueDepthRow>>>);

impl QueueSnapshot {
    pub fn replace(&self, rows: Vec<QueueDepthRow>) {
        *self.0.write().unwrap() = rows;
    }

    fn rows(&self) -> RwLockReadGuard<'_, Vec<QueueDepthRow>> {
        self.0.read().unwrap()
    }

    pub async fn refresh(&self, pool: &sqlx::PgPool) -> AppResult<()> {
        self.replace(utopia_store::jobs::queue_depth_by_base(pool).await?);
        Ok(())
    }
}

/// Each base's name by its id, read on the same tick as the queue, so every metric that names a base by id
/// also carries `kb_name`. A base created since the last read is named by its id until the next one.
#[derive(Clone, Default)]
pub struct BaseNames(Arc<RwLock<HashMap<Uuid, String>>>);

impl BaseNames {
    pub fn replace(&self, names: impl IntoIterator<Item = (Uuid, String)>) {
        *self.0.write().unwrap() = names.into_iter().collect();
    }

    pub async fn refresh(&self, pool: &sqlx::PgPool) -> AppResult<()> {
        self.replace(utopia_store::kbs::names(pool).await?);
        Ok(())
    }

    fn attributes(&self, kb: Option<Uuid>) -> [KeyValue; 2] {
        let id = base_label(kb);
        let name = kb
            .and_then(|kb| self.0.read().unwrap().get(&kb).cloned())
            .unwrap_or_else(|| id.clone());
        [KeyValue::new("kb", id), KeyValue::new("kb_name", name)]
    }
}

pub fn observe_queue_size(
    meter: &Meter,
    snapshot: &QueueSnapshot,
    names: &BaseNames,
) -> ObservableGauge<i64> {
    let (snapshot, names) = (snapshot.clone(), names.clone());
    meter
        .i64_observable_gauge("utopia.jobs.queue.size")
        .with_callback(move |observer| {
            for row in snapshot.rows().iter() {
                observer.observe(row.count, &queue_attributes(row, &names));
            }
        })
        .build()
}

pub fn observe_oldest_wait(
    meter: &Meter,
    snapshot: &QueueSnapshot,
    names: &BaseNames,
    now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
) -> ObservableGauge<f64> {
    let (snapshot, names) = (snapshot.clone(), names.clone());
    meter
        .f64_observable_gauge("utopia.jobs.queue.oldest_wait")
        .with_unit("s")
        .with_callback(move |observer| {
            for row in snapshot.rows().iter().filter(|row| row.status == "queued") {
                let wait = (now() - row.oldest).num_milliseconds() as f64 / 1000.0;
                observer.observe(wait, &queue_attributes(row, &names));
            }
        })
        .build()
}

/// The job worker's view of its pool and slots (RC-051): the pool's open, idle and maximum connections, the jobs running on the
/// regular slots and on the no-chat lane, and how long claiming has been paused, 0 while the worker claims.
pub fn observe_worker(
    meter: &Meter,
    pool: &sqlx::PgPool,
    gauges: &WorkerGauges,
) -> (
    ObservableGauge<i64>,
    ObservableGauge<i64>,
    ObservableGauge<f64>,
) {
    let pool = pool.clone();
    let connections = meter
        .i64_observable_gauge("utopia.db.pool.connections")
        .with_callback(move |observer| {
            let open = i64::from(pool.size());
            let idle = pool.num_idle() as i64;
            let max = i64::from(pool.options().get_max_connections());
            observer.observe(open, &[KeyValue::new("state", "open")]);
            observer.observe(idle, &[KeyValue::new("state", "idle")]);
            observer.observe(max, &[KeyValue::new("state", "max")]);
        })
        .build();
    let slots = gauges.clone();
    let running = meter
        .i64_observable_gauge("utopia.jobs.worker.running")
        .with_callback(move |observer| {
            let regular = slots.running.load(std::sync::atomic::Ordering::Relaxed) as i64;
            let lane = slots.in_lane.load(std::sync::atomic::Ordering::Relaxed) as i64;
            observer.observe(regular, &[KeyValue::new("slot", "regular")]);
            observer.observe(lane, &[KeyValue::new("slot", "no_chat_lane")]);
        })
        .build();
    let pause = gauges.clone();
    let paused = meter
        .f64_observable_gauge("utopia.jobs.claiming.paused")
        .with_unit("s")
        .with_callback(move |observer| {
            let paused_for = pause.paused_for(Utc::now()).unwrap_or_default();
            observer.observe(paused_for.as_secs_f64(), &[]);
        })
        .build();
    (connections, running, paused)
}

pub fn otlp_endpoint(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    env("OTEL_EXPORTER_OTLP_ENDPOINT").filter(|endpoint| !endpoint.trim().is_empty())
}

pub fn exports_traces(env: impl Fn(&str) -> Option<String>) -> bool {
    !env("OTEL_TRACES_EXPORTER")
        .is_some_and(|exporter| exporter.trim().eq_ignore_ascii_case("none"))
}

pub fn otel_filter(env: impl Fn(&str) -> Option<String>) -> tracing_subscriber::EnvFilter {
    env("UTOPIA_OTEL_FILTER")
        .filter(|directives| !directives.trim().is_empty())
        .map_or_else(|| "info".into(), tracing_subscriber::EnvFilter::new)
}

const DEFAULT_SERVICE_NAME: &str = "utopia-server";

pub struct Telemetry {
    meter_provider: SdkMeterProvider,
    tracer_provider: Option<SdkTracerProvider>,
}

impl Telemetry {
    pub fn meter(&self) -> Meter {
        self.meter_provider.meter(DEFAULT_SERVICE_NAME)
    }
}

impl Drop for Telemetry {
    fn drop(&mut self) {
        if let Err(e) = self.meter_provider.shutdown() {
            tracing::warn!(error = %e, "metrics provider shutdown failed");
        }
        if let Some(Err(e)) = self
            .tracer_provider
            .as_ref()
            .map(|provider| provider.shutdown())
        {
            tracing::warn!(error = %e, "tracer provider shutdown failed");
        }
    }
}

pub type TraceLayer<S> = Option<OpenTelemetryLayer<S, SdkTracer>>;

/// Exports when `OTEL_EXPORTER_OTLP_ENDPOINT` is set; the protocol comes from
/// `OTEL_EXPORTER_OTLP_PROTOCOL` (http/protobuf by default, grpc on request) and
/// `OTEL_TRACES_EXPORTER=none` keeps metrics only. Other `OTEL_*` variables are read by the SDK.
pub fn init<S>() -> anyhow::Result<Option<(Telemetry, TraceLayer<S>)>>
where
    S: Subscriber + for<'span> LookupSpan<'span>,
{
    if otlp_endpoint(|name| std::env::var(name).ok()).is_none() {
        return Ok(None);
    }
    let mut resource = Resource::builder();
    if std::env::var_os("OTEL_SERVICE_NAME").is_none() {
        resource = resource.with_service_name(DEFAULT_SERVICE_NAME);
    }
    let resource = resource.build();

    let meter_provider = SdkMeterProvider::builder()
        .with_resource(resource.clone())
        .with_reader(PeriodicReader::builder(MetricExporter::builder().build()?).build())
        .build();
    let tracer_provider = if exports_traces(|name| std::env::var(name).ok()) {
        Some(
            SdkTracerProvider::builder()
                .with_resource(resource)
                .with_batch_exporter(SpanExporter::builder().build()?)
                .build(),
        )
    } else {
        None
    };
    let layer = tracer_provider.as_ref().map(|provider| {
        tracing_opentelemetry::layer().with_tracer(provider.tracer(DEFAULT_SERVICE_NAME))
    });
    Ok(Some((
        Telemetry {
            meter_provider,
            tracer_provider,
        },
        layer,
    )))
}

#[derive(Clone)]
pub struct ModelCallMetrics {
    duration: Histogram<f64>,
    tokens: Counter<u64>,
    names: BaseNames,
}

impl ModelCallMetrics {
    pub fn new(meter: &Meter, names: BaseNames) -> Self {
        Self {
            duration: meter
                .f64_histogram("utopia.llm.call.duration")
                .with_unit("s")
                .build(),
            tokens: meter.u64_counter("utopia.llm.tokens").build(),
            names,
        }
    }
}

pub struct ModelCall<'a> {
    pub model: &'a str,
    pub task: &'a str,
    pub kb: Uuid,
    pub duration: std::time::Duration,
    pub outcome: &'a str,
    pub usage: Option<utopia_llm::Usage>,
}

pub fn record_model_call(metrics: &ModelCallMetrics, call: &ModelCall) {
    let mut attributes = vec![
        KeyValue::new("model", call.model.to_string()),
        KeyValue::new("task", call.task.to_string()),
        KeyValue::new("outcome", call.outcome.to_string()),
    ];
    attributes.extend(metrics.names.attributes(Some(call.kb)));
    metrics
        .duration
        .record(call.duration.as_secs_f64(), &attributes);
    let Some(usage) = call.usage else {
        return;
    };
    for (kind, count) in [
        ("prompt", usage.prompt_tokens),
        ("completion", usage.completion_tokens),
    ] {
        let mut labelled = attributes.clone();
        labelled.push(KeyValue::new("kind", kind));
        metrics.tokens.add(count, &labelled);
    }
}

pub fn observe_model_calls(metrics: ModelCallMetrics, kb: Uuid) -> utopia_llm::CallObserver {
    Arc::new(move |record| {
        record_model_call(
            &metrics,
            &ModelCall {
                model: &record.model,
                task: &record.task,
                kb,
                duration: record.duration,
                outcome: record.outcome,
                usage: record.usage,
            },
        )
    })
}

#[derive(Clone)]
pub struct JobMetrics {
    completed: Counter<u64>,
    duration: Histogram<f64>,
    names: BaseNames,
}

impl JobMetrics {
    pub fn new(meter: &Meter, names: BaseNames) -> Self {
        Self {
            completed: meter.u64_counter("utopia.jobs.completed").build(),
            duration: meter
                .f64_histogram("utopia.jobs.duration")
                .with_unit("s")
                .build(),
            names,
        }
    }
}

pub struct JobOutcome<'a> {
    pub kind: &'a str,
    pub kb: Option<Uuid>,
    pub outcome: &'a str,
    pub duration: std::time::Duration,
}

pub fn record_job_outcome(metrics: &JobMetrics, job: &JobOutcome) {
    let [kb, kb_name] = metrics.names.attributes(job.kb);
    let attributes = [
        KeyValue::new("kind", job.kind.to_string()),
        kb,
        kb_name,
        KeyValue::new("outcome", job.outcome.to_string()),
    ];
    metrics.completed.add(1, &attributes);
    metrics
        .duration
        .record(job.duration.as_secs_f64(), &attributes);
}

fn base_label(kb: Option<Uuid>) -> String {
    kb.map_or_else(|| "none".to_string(), |id| id.to_string())
}

fn queue_attributes(row: &QueueDepthRow, names: &BaseNames) -> [KeyValue; 4] {
    let [kb, kb_name] = names.attributes(row.kb_id);
    [
        kb,
        kb_name,
        KeyValue::new("lane", row.lane.to_string()),
        KeyValue::new("status", row.status.clone()),
    ]
}

#[cfg(test)]
#[path = "telemetry_worker_tests.rs"]
mod worker_tests;

#[cfg(test)]
mod tests {
    use super::{
        exports_traces, observe_model_calls, observe_oldest_wait, observe_queue_size, otel_filter,
        otlp_endpoint, record_job_outcome, record_model_call, BaseNames, JobMetrics, JobOutcome,
        ModelCall, ModelCallMetrics, QueueSnapshot,
    };
    use chrono::{Duration, Utc};
    use opentelemetry::metrics::MeterProvider;
    use opentelemetry::trace::TracerProvider;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, GaugeDataPoint, MetricData};
    use opentelemetry_sdk::metrics::{InMemoryMetricExporter, SdkMeterProvider};
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration as StdDuration;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::Layer;
    use utopia_llm::Usage;
    use utopia_store::jobs::QueueDepthRow;
    use uuid::Uuid;

    #[test]
    fn a_debug_span_stays_out_of_the_export_by_default() {
        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build();
        let otel_layer = tracing_opentelemetry::layer()
            .with_tracer(provider.tracer("test"))
            .with_filter(otel_filter(|_| None));
        let subscriber = tracing_subscriber::registry().with(otel_layer);

        tracing::subscriber::with_default(subscriber, || {
            drop(tracing::info_span!(target: "utopia_server", "kept").entered());
            drop(tracing::debug_span!(target: "utopia_server", "dropped").entered());
        });
        provider.force_flush().unwrap();

        let exported: Vec<String> = exporter
            .get_finished_spans()
            .unwrap()
            .into_iter()
            .map(|span| span.name.into_owned())
            .collect();
        assert_eq!(exported, vec!["kept".to_string()]);
    }

    #[test]
    fn traces_exporter_none_turns_trace_export_off() {
        let lookup = |name: &str| (name == "OTEL_TRACES_EXPORTER").then(|| "none".to_string());
        assert!(!exports_traces(lookup));
    }

    #[test]
    fn no_endpoint_leaves_export_off() {
        assert_eq!(otlp_endpoint(|_| None), None);
    }

    #[test]
    fn a_blank_endpoint_leaves_export_off() {
        assert_eq!(otlp_endpoint(|_| Some("  ".to_string())), None);
    }

    #[test]
    fn an_endpoint_turns_export_on() {
        let lookup = |name: &str| {
            (name == "OTEL_EXPORTER_OTLP_ENDPOINT").then(|| "http://collector:4317".to_string())
        };
        assert_eq!(
            otlp_endpoint(lookup),
            Some("http://collector:4317".to_string())
        );
    }

    #[test]
    fn two_queue_rows_export_two_points_labelled_by_base_lane_and_status() {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        let snapshot = QueueSnapshot::default();
        let _gauge =
            observe_queue_size(&provider.meter("utopia"), &snapshot, &BaseNames::default());
        let kb_id = Uuid::new_v4();
        snapshot.replace(vec![
            queue_row(Some(kb_id), 1, "queued", 3),
            queue_row(None, 2, "running", 5),
        ]);

        provider.force_flush().unwrap();

        let expected = BTreeSet::from([
            (kb_id.to_string(), "1".to_string(), "queued".to_string(), 3),
            (
                "none".to_string(),
                "2".to_string(),
                "running".to_string(),
                5,
            ),
        ]);
        assert_eq!(exported_points(&exporter), expected);
    }

    fn queue_row(kb_id: Option<Uuid>, lane: i16, status: &str, count: i64) -> QueueDepthRow {
        QueueDepthRow {
            kb_id,
            lane,
            status: status.into(),
            count,
            oldest: Utc::now(),
        }
    }

    type ExportedPoint = (String, String, String, i64);

    fn labels<T>(point: &GaugeDataPoint<T>) -> (String, String, String) {
        let attr = |key: &str| {
            point
                .attributes()
                .find(|kv| kv.key.as_str() == key)
                .map(|kv| kv.value.to_string())
                .unwrap()
        };
        (attr("kb"), attr("lane"), attr("status"))
    }

    fn exported_points(exporter: &InMemoryMetricExporter) -> BTreeSet<ExportedPoint> {
        exporter
            .get_finished_metrics()
            .unwrap()
            .iter()
            .flat_map(|resource| resource.scope_metrics())
            .flat_map(|scope| scope.metrics())
            .filter_map(|metric| match metric.data() {
                AggregatedMetrics::I64(MetricData::Gauge(gauge)) => Some(gauge),
                _ => None,
            })
            .flat_map(|gauge| gauge.data_points())
            .map(|point| {
                let (kb, lane, status) = labels(point);
                (kb, lane, status, point.value())
            })
            .collect()
    }

    #[test]
    fn a_job_queued_ninety_seconds_ago_reports_a_ninety_second_wait() {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        let snapshot = QueueSnapshot::default();
        let now = Utc::now();
        let _gauge = observe_oldest_wait(
            &provider.meter("utopia"),
            &snapshot,
            &BaseNames::default(),
            move || now,
        );
        let kb_id = Uuid::new_v4();
        snapshot.replace(vec![
            QueueDepthRow {
                oldest: now - Duration::seconds(90),
                ..queue_row(Some(kb_id), 0, "queued", 3)
            },
            QueueDepthRow {
                oldest: now - Duration::seconds(600),
                ..queue_row(Some(kb_id), 0, "running", 1)
            },
        ]);

        provider.force_flush().unwrap();

        let expected = vec![(
            kb_id.to_string(),
            "0".to_string(),
            "queued".to_string(),
            90.0,
        )];
        assert_eq!(exported_wait_points(&exporter), expected);
    }

    fn exported_wait_points(
        exporter: &InMemoryMetricExporter,
    ) -> Vec<(String, String, String, f64)> {
        exporter
            .get_finished_metrics()
            .unwrap()
            .iter()
            .flat_map(|resource| resource.scope_metrics())
            .flat_map(|scope| scope.metrics())
            .filter_map(|metric| match metric.data() {
                AggregatedMetrics::F64(MetricData::Gauge(gauge)) => Some(gauge),
                _ => None,
            })
            .flat_map(|gauge| gauge.data_points())
            .map(|point| {
                let (kb, lane, status) = labels(point);
                (kb, lane, status, point.value())
            })
            .collect()
    }

    #[tokio::test]
    async fn a_refresh_exports_the_queued_job_of_a_new_base() -> anyhow::Result<()> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(());
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        let (org, ws, kb_id) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'queue-refresh-test')")
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'queue-refresh-test')",
        )
        .bind(ws)
        .bind(org)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'queue-refresh-test')",
        )
        .bind(kb_id)
        .bind(ws)
        .execute(&pool)
        .await?;

        let run = async {
            sqlx::query("INSERT INTO jobs (kind, payload) VALUES ('noop', $1)")
                .bind(serde_json::json!({ "kb_id": kb_id }))
                .execute(&pool)
                .await?;
            let exporter = InMemoryMetricExporter::default();
            let provider = SdkMeterProvider::builder()
                .with_periodic_exporter(exporter.clone())
                .build();
            let snapshot = QueueSnapshot::default();
            let _gauge =
                observe_queue_size(&provider.meter("utopia"), &snapshot, &BaseNames::default());

            snapshot.refresh(&pool).await?;
            provider.force_flush()?;

            let own_points: BTreeSet<_> = exported_points(&exporter)
                .into_iter()
                .filter(|(kb, ..)| *kb == kb_id.to_string())
                .collect();
            let expected =
                BTreeSet::from([(kb_id.to_string(), "0".to_string(), "queued".to_string(), 1)]);
            assert_eq!(own_points, expected);
            Ok::<_, anyhow::Error>(())
        }
        .await;

        let _ = sqlx::query("DELETE FROM jobs WHERE payload->>'kb_id' = $1")
            .bind(kb_id.to_string())
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(org)
            .execute(&pool)
            .await;
        run
    }

    type Labels = BTreeMap<String, String>;

    fn labels_of<'a>(attributes: impl Iterator<Item = &'a opentelemetry::KeyValue>) -> Labels {
        attributes
            .map(|kv| (kv.key.to_string(), kv.value.to_string()))
            .collect()
    }

    type Durations = Vec<(Labels, u64, f64)>;
    type Tokens = BTreeSet<(Labels, u64)>;

    fn exported_model_call(exporter: &InMemoryMetricExporter) -> (Durations, Tokens) {
        exported_durations_and_counts(exporter, "utopia.llm.call.duration", "utopia.llm.tokens")
    }

    fn exported_durations_and_counts(
        exporter: &InMemoryMetricExporter,
        duration_name: &str,
        count_name: &str,
    ) -> (Durations, Tokens) {
        let mut durations = Vec::new();
        let mut counts = BTreeSet::new();
        for metric in exporter
            .get_finished_metrics()
            .unwrap()
            .iter()
            .flat_map(|resource| resource.scope_metrics())
            .flat_map(|scope| scope.metrics())
        {
            match metric.data() {
                AggregatedMetrics::F64(MetricData::Histogram(h))
                    if metric.name() == duration_name =>
                {
                    durations.extend(
                        h.data_points().map(|point| {
                            (labels_of(point.attributes()), point.count(), point.sum())
                        }),
                    );
                }
                AggregatedMetrics::U64(MetricData::Sum(sum)) if metric.name() == count_name => {
                    counts.extend(
                        sum.data_points()
                            .map(|point| (labels_of(point.attributes()), point.value())),
                    );
                }
                _ => {}
            }
        }
        (durations, counts)
    }

    #[test]
    fn a_retried_job_counts_once_and_records_its_time_under_its_base() {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        let metrics = JobMetrics::new(&provider.meter("utopia"), BaseNames::default());
        let kb_id = Uuid::new_v4();

        record_job_outcome(
            &metrics,
            &JobOutcome {
                kind: "extract",
                kb: Some(kb_id),
                outcome: "retry",
                duration: StdDuration::from_secs(3),
            },
        );
        provider.force_flush().unwrap();

        let labels = Labels::from([
            ("kind".to_string(), "extract".to_string()),
            ("kb".to_string(), kb_id.to_string()),
            ("kb_name".to_string(), kb_id.to_string()),
            ("outcome".to_string(), "retry".to_string()),
        ]);
        let (durations, completed) = exported_durations_and_counts(
            &exporter,
            "utopia.jobs.duration",
            "utopia.jobs.completed",
        );

        assert_eq!(
            (durations, completed),
            (
                vec![(labels.clone(), 1, 3.0)],
                BTreeSet::from([(labels, 1)])
            )
        );
    }

    #[test]
    fn a_successful_call_records_its_time_and_both_token_counts() {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        let metrics = ModelCallMetrics::new(&provider.meter("utopia"), BaseNames::default());
        let kb_id = Uuid::new_v4();

        record_model_call(
            &metrics,
            &ModelCall {
                model: "gpt-x",
                task: "extraction",
                kb: kb_id,
                duration: StdDuration::from_millis(1500),
                outcome: "ok",
                usage: Some(Usage {
                    prompt_tokens: 120,
                    completion_tokens: 30,
                }),
            },
        );
        provider.force_flush().unwrap();

        let call = |extra: Option<(&str, &str)>| {
            let mut labels = Labels::from([
                ("model".to_string(), "gpt-x".to_string()),
                ("task".to_string(), "extraction".to_string()),
                ("kb".to_string(), kb_id.to_string()),
                ("kb_name".to_string(), kb_id.to_string()),
                ("outcome".to_string(), "ok".to_string()),
            ]);
            labels.extend(extra.map(|(key, value)| (key.to_string(), value.to_string())));
            labels
        };
        let (durations, tokens) = exported_model_call(&exporter);

        assert_eq!(durations, vec![(call(None), 1, 1.5)]);
        assert_eq!(
            tokens,
            BTreeSet::from([
                (call(Some(("kind", "prompt"))), 120),
                (call(Some(("kind", "completion"))), 30),
            ])
        );
    }

    #[test]
    fn an_observer_for_a_base_records_the_reported_call_under_that_base() {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        let metrics = ModelCallMetrics::new(&provider.meter("utopia"), BaseNames::default());
        let kb_id = Uuid::new_v4();
        let observer = observe_model_calls(metrics, kb_id);

        observer(&utopia_llm::CallRecord {
            model: "gpt-x".to_string(),
            task: "extract".to_string(),
            duration: StdDuration::from_secs(2),
            outcome: "ok",
            usage: Some(Usage {
                prompt_tokens: 11,
                completion_tokens: 7,
            }),
        });
        provider.force_flush().unwrap();

        let call = |extra: Option<(&str, &str)>| {
            let mut labels = Labels::from([
                ("model".to_string(), "gpt-x".to_string()),
                ("task".to_string(), "extract".to_string()),
                ("kb".to_string(), kb_id.to_string()),
                ("kb_name".to_string(), kb_id.to_string()),
                ("outcome".to_string(), "ok".to_string()),
            ]);
            labels.extend(extra.map(|(key, value)| (key.to_string(), value.to_string())));
            labels
        };
        let (durations, tokens) = exported_model_call(&exporter);

        assert_eq!(
            (durations, tokens),
            (
                vec![(call(None), 1, 2.0)],
                BTreeSet::from([
                    (call(Some(("kind", "prompt"))), 11),
                    (call(Some(("kind", "completion"))), 7),
                ])
            )
        );
    }

    fn kb_names_of_gauges(exporter: &InMemoryMetricExporter) -> BTreeSet<(String, String)> {
        exporter
            .get_finished_metrics()
            .unwrap()
            .iter()
            .flat_map(|resource| resource.scope_metrics())
            .flat_map(|scope| scope.metrics())
            .filter_map(|metric| match metric.data() {
                AggregatedMetrics::I64(MetricData::Gauge(gauge)) => Some(gauge),
                _ => None,
            })
            .flat_map(|gauge| gauge.data_points())
            .map(|point| {
                let labels = labels_of(point.attributes());
                (labels["kb"].clone(), labels["kb_name"].clone())
            })
            .collect()
    }

    #[test]
    fn a_queue_row_of_base_re_cinq_lore_is_named_re_cinq_lore_and_one_with_no_base_none() {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        let snapshot = QueueSnapshot::default();
        let names = BaseNames::default();
        let _gauge = observe_queue_size(&provider.meter("utopia"), &snapshot, &names);
        let kb_id = Uuid::new_v4();
        names.replace([(kb_id, "re-cinq/lore".to_string())]);
        snapshot.replace(vec![
            queue_row(Some(kb_id), 1, "queued", 3),
            queue_row(None, 2, "running", 5),
        ]);

        provider.force_flush().unwrap();

        let expected = BTreeSet::from([
            (kb_id.to_string(), "re-cinq/lore".to_string()),
            ("none".to_string(), "none".to_string()),
        ]);
        assert_eq!(kb_names_of_gauges(&exporter), expected);
    }

    #[test]
    fn a_job_of_base_re_cinq_lore_is_counted_under_kb_name_re_cinq_lore() {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        let names = BaseNames::default();
        let metrics = JobMetrics::new(&provider.meter("utopia"), names.clone());
        let kb_id = Uuid::new_v4();
        names.replace([(kb_id, "re-cinq/lore".to_string())]);

        record_job_outcome(
            &metrics,
            &JobOutcome {
                kind: "extract",
                kb: Some(kb_id),
                outcome: "ok",
                duration: StdDuration::from_secs(1),
            },
        );
        provider.force_flush().unwrap();

        let (_, completed) = exported_durations_and_counts(
            &exporter,
            "utopia.jobs.duration",
            "utopia.jobs.completed",
        );
        let named: Vec<_> = completed
            .iter()
            .map(|(labels, _)| labels["kb_name"].as_str())
            .collect();
        assert_eq!(named, vec!["re-cinq/lore"]);
    }

    #[test]
    fn a_model_call_of_base_re_cinq_lore_is_timed_under_kb_name_re_cinq_lore() {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        let names = BaseNames::default();
        let metrics = ModelCallMetrics::new(&provider.meter("utopia"), names.clone());
        let kb_id = Uuid::new_v4();
        names.replace([(kb_id, "re-cinq/lore".to_string())]);

        record_model_call(
            &metrics,
            &ModelCall {
                model: "gpt-x",
                task: "extraction",
                kb: kb_id,
                duration: StdDuration::from_secs(1),
                outcome: "ok",
                usage: None,
            },
        );
        provider.force_flush().unwrap();

        let (durations, _) = exported_model_call(&exporter);
        let named: Vec<_> = durations
            .iter()
            .map(|(labels, ..)| labels["kb_name"].as_str())
            .collect();
        assert_eq!(named, vec!["re-cinq/lore"]);
    }

    #[tokio::test]
    async fn a_refresh_reads_the_name_of_base_kb_names_refresh_test() -> anyhow::Result<()> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(());
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        let (org, ws, kb_id) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'kb-names-refresh-test')")
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'kb-names-refresh-test')",
        )
        .bind(ws)
        .bind(org)
        .execute(&pool)
        .await?;

        let run = async {
            sqlx::query(
                "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'kb-names-refresh-test')",
            )
            .bind(kb_id)
            .bind(ws)
            .execute(&pool)
            .await?;
            let exporter = InMemoryMetricExporter::default();
            let provider = SdkMeterProvider::builder()
                .with_periodic_exporter(exporter.clone())
                .build();
            let snapshot = QueueSnapshot::default();
            let names = BaseNames::default();
            let _gauge = observe_queue_size(&provider.meter("utopia"), &snapshot, &names);
            snapshot.replace(vec![queue_row(Some(kb_id), 0, "queued", 1)]);

            names.refresh(&pool).await?;
            provider.force_flush()?;

            let expected =
                BTreeSet::from([(kb_id.to_string(), "kb-names-refresh-test".to_string())]);
            assert_eq!(kb_names_of_gauges(&exporter), expected);
            Ok::<_, anyhow::Error>(())
        }
        .await;

        let _ = sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(org)
            .execute(&pool)
            .await;
        run
    }
}
