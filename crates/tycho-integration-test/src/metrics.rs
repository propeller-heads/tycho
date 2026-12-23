use actix_web::{rt::System, web, App, HttpResponse, HttpServer, Responder};
use metrics::{counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram};
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use miette::{Context, IntoDiagnostic, Result};
use tracing::info;
use tycho_client::feed::SynchronizerState;

/// Initialize the metrics registry and describe all metrics
pub fn initialize_metrics() {
    describe_histogram!(
        "tycho_integration_block_processing_duration_seconds",
        "Latency from block timestamp to protocol component receipt: positive = Tycho was slower \
         than the block, negative = Tycho was faster (clock skew or pre-delivery)"
    );
    describe_counter!(
        "tycho_integration_simulation_get_limits_failures_total",
        "Total number of failed get_limits operations"
    );
    describe_counter!(
        "tycho_integration_simulation_get_limits_success_total",
        "Total number of successful get_limits operations"
    );
    describe_counter!(
        "tycho_integration_simulation_get_amount_out_failures_total",
        "Total number of failed get_amount_out operations"
    );
    describe_counter!(
        "tycho_integration_simulation_get_amount_out_success_total",
        "Total number of successful get_amount_out operations"
    );
    describe_histogram!(
        "tycho_integration_simulation_get_amount_out_duration_seconds",
        "Time taken to execute get_amount_out operations"
    );
    describe_counter!(
        "tycho_integration_simulation_execution_success_total",
        "Total number of successful execution simulations"
    );
    describe_counter!(
        "tycho_integration_simulation_execution_failures_total",
        "Total number of failed execution simulations"
    );
    describe_counter!(
        "tycho_integration_simulation_execution_reverts_total",
        "Total number of reverted execution simulations"
    );
    describe_counter!(
        "tycho_integration_execution_stale_quotes_total",
        "Price level stream swaps simulated without simulation overrides that reverted on the \
         venue's freshness guard (expected outcome; the execution comparison is skipped)"
    );
    describe_counter!(
        "tycho_integration_price_level_target_block_misses_total",
        "Price level stream updates dropped because the RPC did not serve the quoted target \
         block within the poll window"
    );
    describe_counter!(
        "tycho_integration_price_level_simulation_overrides_missing_total",
        "Price level stream swaps simulated without simulation overrides, because the stream \
         attached none to the quote's state"
    );
    describe_histogram!(
        "tycho_integration_simulation_execution_slippage_ratio",
        "Slippage between the fee-deducted simulated amount and the executed amount, in percent: \
         positive when the execution paid more"
    );
    describe_gauge!(
        "tycho_integration_protocol_sync_state",
        "Current synchronization state per protocol (1=Started, 2=Ready, 3=Delayed, 4=Stale, \
         5=Advanced, 6=Ended, 7=Skipped — Tycho reported Ready but RPC block was ahead)"
    );
    describe_gauge!(
        "tycho_integration_protocol_pool_count",
        "Current number of pools (components) being streamed per protocol"
    );
    describe_counter!(
        "tycho_integration_protocol_updates_skipped_total",
        "Total number of protocol updates skipped due to being behind current block"
    );
    describe_counter!(
        "tycho_integration_next_block_swaps_unpriced_total",
        "Next-block swaps not simulated because their update is priced for another block than the \
         next, by protocol"
    );
    describe_counter!(
        "tycho_integration_protocol_updates_sampled_out_total",
        "Protocol updates whose state was ingested but not tested, by --test-every-n-updates"
    );
    describe_histogram!(
        "tycho_integration_protocol_update_block_delay_blocks",
        "Number of blocks behind current that protocol updates are received"
    );
    describe_counter!(
        "tycho_integration_validation_failures_total",
        "Total number of failed state validations"
    );
    describe_histogram!(
        "tycho_integration_simulation_gas_signed_error_ratio",
        "Signed gas estimation error as a fraction of actual gas: (estimated - actual) / actual. \
         Positive = overestimate, negative = underestimate"
    );
    describe_histogram!(
        "tycho_integration_simulation_gas_signed_error_absolute",
        "Signed gas estimation error in absolute gas units: estimated - actual. \
         Positive = overestimate, negative = underestimate"
    );
    describe_counter!(
        "tycho_integration_check_total",
        "Strict-mode check outcomes of limit probes, by protocol, check (exec.ladder, \
         limits.at_limit, limits.past_limit, limits.max_output, sim.ladder), outcome (pass, fail, \
         not_run), reason and probe size"
    );
    describe_gauge!(
        "tycho_integration_strict_protocol",
        "1 for each protocol whose package is in strict mode, and so gets limit probes"
    );
    describe_gauge!(
        "tycho_integration_strict_tolerance_bps",
        "The execution tolerance a strict protocol's package declares, in bps; 0 when it declares \
         none, since strict mode is then exact, and unset when it declares only wei. A \
         component's own declaration overrides it"
    );
    describe_histogram!(
        "tycho_integration_probe_drift_bps",
        "Signed difference between a probe's executed and simulated amount out, in bps of the \
         executed amount, after the router fee: positive = the simulation underquotes"
    );
}

/// Record the duration between block timestamp and component receipt.
/// `block_type` is `"full"` for confirmed blocks and `"partial"` for flashblock updates.
pub fn record_block_processing_duration(duration_seconds: f64, block_type: &str) {
    histogram!(
        "tycho_integration_block_processing_duration_seconds",
        "block_type" => block_type.to_string()
    )
    .record(duration_seconds);
}

/// Record a failed get_limits operation
pub fn record_get_limits_failure(protocol: &str) {
    counter!(
        "tycho_integration_simulation_get_limits_failures_total",
        "protocol" => protocol.to_string(),
    )
    .increment(1);
}

/// Record a successful get_limits operation
pub fn record_get_limits_success(protocol: &str) {
    counter!(
        "tycho_integration_simulation_get_limits_success_total",
        "protocol" => protocol.to_string(),
    )
    .increment(1);
}

/// Record a failed get_amount_out operation
pub fn record_get_amount_out_failure(protocol: &str) {
    counter!(
        "tycho_integration_simulation_get_amount_out_failures_total",
        "protocol" => protocol.to_string(),
    )
    .increment(1);
}

/// Record a successful get_amount_out operation
pub fn record_get_amount_out_success(protocol: &str) {
    counter!(
        "tycho_integration_simulation_get_amount_out_success_total",
        "protocol" => protocol.to_string(),
    )
    .increment(1);
}

/// Record the duration of a get_amount_out operation
pub fn record_get_amount_out_duration(protocol: &str, duration_seconds: f64) {
    histogram!(
        "tycho_integration_simulation_get_amount_out_duration_seconds",
        "protocol" => protocol.to_string(),
    )
    .record(duration_seconds);
}

/// Record a successful execution simulation
pub fn record_simulation_execution_success(protocol: &str) {
    counter!(
        "tycho_integration_simulation_execution_success_total",
        "protocol" => protocol.to_string(),
    )
    .increment(1);
}

/// Record a reverted execution simulation
pub fn record_simulation_execution_revert(protocol: &str, error_category: &str) {
    counter!(
        "tycho_integration_simulation_execution_reverts_total",
        "protocol" => protocol.to_string(),
        "error_category" => error_category.to_string(),
    )
    .increment(1);
}

/// Record a price level stream swap that was simulated without simulation overrides and reverted
/// on the venue's freshness guard.
pub fn record_execution_stale_quote(protocol: &str) {
    counter!(
        "tycho_integration_execution_stale_quotes_total",
        "protocol" => protocol.to_string(),
    )
    .increment(1);
}

/// Record a failed execution simulation
pub fn record_simulation_execution_failure(protocol: &str, error_category: &str) {
    counter!(
        "tycho_integration_simulation_execution_failures_total",
        "protocol" => protocol.to_string(),
        "error_category" => error_category.to_string(),
    )
    .increment(1);
}

/// Record one strict-mode check outcome of a limit probe. `reason` names why a check failed or did
/// not run, from a fixed set, and is empty for a pass.
pub fn record_check(protocol: &str, check: &str, outcome: &str, reason: &str, size: &str) {
    counter!(
        "tycho_integration_check_total",
        "protocol" => protocol.to_string(),
        "check" => check.to_string(),
        "outcome" => outcome.to_string(),
        "reason" => reason.to_string(),
        "size" => size.to_string(),
    )
    .increment(1);
}

/// Mark `protocol` as strict, so dashboards can list the protocols that get limit probes, and
/// record the bps tolerance its package declares, which judges the probes of every component
/// that declares none. A package that declares only `wei` has no bps tolerance, and none is set.
pub fn record_strict_protocol(protocol: &str, tolerance_bps: Option<f64>) {
    gauge!(
        "tycho_integration_strict_protocol",
        "protocol" => protocol.to_string(),
    )
    .set(1.0);
    if let Some(bps) = tolerance_bps {
        gauge!(
            "tycho_integration_strict_tolerance_bps",
            "protocol" => protocol.to_string(),
        )
        .set(bps);
    }
}

/// Record the drift of a probe that executed, in bps of the executed amount.
pub fn record_probe_drift(protocol: &str, size: &str, drift_bps: f64) {
    histogram!(
        "tycho_integration_probe_drift_bps",
        "protocol" => protocol.to_string(),
        "size" => size.to_string(),
    )
    .record(drift_bps);
}

/// Record slippage between simulation and execution
pub fn record_execution_slippage(protocol: &str, slippage_ratio: f64) {
    histogram!(
        "tycho_integration_simulation_execution_slippage_ratio",
        "protocol" => protocol.to_string(),
    )
    .record(slippage_ratio);
}

/// Record the current synchronization state of a protocol
pub fn record_protocol_sync_state(protocol: &str, sync_state: &SynchronizerState) {
    let state_value = match sync_state {
        SynchronizerState::Started => 1.0,
        SynchronizerState::Ready(_) => 2.0,
        SynchronizerState::Delayed(_) => 3.0,
        SynchronizerState::Stale(_) => 4.0,
        SynchronizerState::Advanced(_) => 5.0,
        SynchronizerState::Ended(_) => 6.0,
    };
    gauge!(
        "tycho_integration_protocol_sync_state",
        "protocol" => protocol.to_string()
    )
    .set(state_value);
}

/// Record the current number of pools (components) being streamed for a protocol.
pub fn record_protocol_pool_count(protocol: &str, count: usize) {
    gauge!(
        "tycho_integration_protocol_pool_count",
        "protocol" => protocol.to_string()
    )
    .set(count as f64);
}

/// Record that an update was skipped because the RPC did not serve its block: the RPC was
/// already ahead of the update block, or never reached it within the poll attempts.
///
/// The protocol's `SynchronizerState` may report Ready in this case — the lag is only
/// observable by comparing the update block against the RPC's block.
pub fn record_protocol_sync_state_skipped(protocol: &str) {
    gauge!(
        "tycho_integration_protocol_sync_state",
        "protocol" => protocol.to_string()
    )
    .set(7.0);
}

/// Mark a protocol as Ready, for streams that carry no `SynchronizerState`.
pub fn mark_protocol_ready(protocol: &str) {
    gauge!(
        "tycho_integration_protocol_sync_state",
        "protocol" => protocol.to_string()
    )
    .set(2.0); // 2 = Ready
}

/// Record a price level stream update dropped because the RPC never served its target block.
pub fn record_price_level_target_block_miss() {
    counter!("tycho_integration_price_level_target_block_misses_total").increment(1);
}

/// Record a swap of `protocol` simulated without simulation overrides, because the stream attached
/// none to its quote's state.
pub fn record_price_level_simulation_overrides_missing(protocol: &str) {
    counter!(
        "tycho_integration_price_level_simulation_overrides_missing_total",
        "protocol" => protocol.to_string()
    )
    .increment(1);
}

/// Explicitly mark a protocol as stale when no update has been received within the expected window.
///
/// Unlike `record_protocol_sync_state`, this is called by the staleness watchdog when the stream
/// has gone silent — the SynchronizerState itself cannot be queried in that case.
pub fn mark_protocol_stale(protocol: &str) {
    gauge!(
        "tycho_integration_protocol_sync_state",
        "protocol" => protocol.to_string()
    )
    .set(4.0); // 4 = Stale
}

/// Record when a protocol update is skipped because it's behind the current block
pub fn record_protocol_update_skipped() {
    counter!("tycho_integration_protocol_updates_skipped_total").increment(1);
}

/// Record a next-block swap of `protocol` not simulated because its update is priced for another
/// block than the one after it.
pub fn record_next_block_swap_unpriced(protocol: &str) {
    counter!(
        "tycho_integration_next_block_swaps_unpriced_total",
        "protocol" => protocol.to_string()
    )
    .increment(1);
}

/// Record a protocol update not selected by `--test-every-n-updates` sampling.
///
/// Deliberately separate from `tycho_integration_protocol_updates_skipped_total`: skipped means
/// the harness wanted to test the block but could not; sampled-out is a configured decision.
pub fn record_protocol_update_sampled_out() {
    counter!("tycho_integration_protocol_updates_sampled_out_total").increment(1);
}

/// Record the block delay of protocol updates
pub fn record_protocol_update_block_delay(block_delay: u64) {
    histogram!("tycho_integration_protocol_update_block_delay_blocks").record(block_delay as f64);
}

/// Record signed gas estimation deviation as (estimated - actual) / actual
pub fn record_gas_signed_error_ratio(protocol: &str, estimated_gas: f64, actual_gas: f64) {
    if actual_gas > 0.0 {
        let deviation = (estimated_gas - actual_gas) / actual_gas;
        histogram!(
            "tycho_integration_simulation_gas_signed_error_ratio",
            "protocol" => protocol.to_string(),
        )
        .record(deviation);
    }
}

/// Record signed gas estimation deviation in absolute gas units: estimated - actual
pub fn record_gas_signed_error_absolute(protocol: &str, estimated_gas: f64, actual_gas: f64) {
    if actual_gas > 0.0 {
        let diff = estimated_gas - actual_gas;
        histogram!(
            "tycho_integration_simulation_gas_signed_error_absolute",
            "protocol" => protocol.to_string(),
        )
        .record(diff);
    }
}

/// Record a failed validation
pub fn record_validation_failure(protocol: &str) {
    counter!(
        "tycho_integration_validation_failures_total",
        "protocol" => protocol.to_string(),
    )
    .increment(1);
}

/// Creates and runs the Prometheus metrics exporter using Actix Web.
/// Returns a JoinHandle that should be awaited to detect server failures.
pub async fn create_metrics_exporter(port: u16) -> Result<tokio::task::JoinHandle<Result<()>>> {
    let exporter_builder = PrometheusBuilder::new()
        .set_buckets_for_metric(
            Matcher::Full("tycho_integration_block_processing_duration_seconds".to_string()),
            &[
                -2.0, -1.0, -0.5, 0.0, 0.5, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 12.0, 15.0,
                20.0,
            ],
        )
        .map_err(|e| miette::miette!("Failed to set buckets: {}", e))?
        .set_buckets_for_metric(
            Matcher::Full(
                "tycho_integration_simulation_get_amount_out_duration_seconds".to_string(),
            ),
            &[0.0001, 0.0005, 0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5],
        )
        .map_err(|e| miette::miette!("Failed to set buckets: {}", e))?
        .set_buckets_for_metric(
            Matcher::Full("tycho_integration_simulation_execution_slippage_ratio".to_string()),
            &[
                -10.0, -1.0, -0.5, -0.25, -0.2, -0.15, -0.1, -0.05, -0.01, 0.0, 0.01, 0.05, 0.1,
                0.15, 0.2, 0.25, 0.5, 1.0, 10.0,
            ],
        )
        .map_err(|e| miette::miette!("Failed to set buckets: {}", e))?
        .set_buckets_for_metric(
            Matcher::Full("tycho_integration_probe_drift_bps".to_string()),
            &[-100.0, -10.0, -1.0, -0.1, -0.01, -0.001, 0.0, 0.001, 0.01, 0.1, 1.0, 10.0, 100.0],
        )
        .map_err(|e| miette::miette!("Failed to set buckets: {}", e))?
        .set_buckets_for_metric(
            Matcher::Full("tycho_integration_protocol_update_block_delay_blocks".to_string()),
            &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 7.0, 10.0, 15.0, 20.0, 25.0],
        )
        .map_err(|e| miette::miette!("Failed to set buckets: {}", e))?
        .set_buckets_for_metric(
            Matcher::Full("tycho_integration_simulation_gas_signed_error_ratio".to_string()),
            &[
                -1.0, -0.75, -0.5, -0.25, -0.1, -0.08, -0.06, -0.04, -0.02, 0.0, 0.02, 0.04, 0.06,
                0.08, 0.1, 0.25, 0.5, 0.75, 1.0,
            ],
        )
        .map_err(|e| miette::miette!("Failed to set buckets: {}", e))?;

    let handle = exporter_builder
        .install_recorder()
        .into_diagnostic()
        .wrap_err("Failed to install Prometheus recorder")?;

    // Verify port is available by attempting to bind
    let test_bind = std::net::TcpListener::bind(("0.0.0.0", port))
        .into_diagnostic()
        .wrap_err(format!("Failed to bind metrics server to port {} - port may be in use", port))?;
    drop(test_bind);

    info!("Starting Prometheus metrics server on 0.0.0.0:{}", port);

    // Spawn in a separate thread with its own Actix runtime
    let task = std::thread::spawn(move || {
        System::new().block_on(async move {
            HttpServer::new(move || {
                App::new().route(
                    "/metrics",
                    web::get().to({
                        let handle = handle.clone();
                        move || metrics_handler(handle.clone())
                    }),
                )
            })
            .bind(("0.0.0.0", port))
            .into_diagnostic()
            .wrap_err(format!("Failed to bind metrics server to port {}", port))?
            .run()
            .await
            .into_diagnostic()
            .wrap_err("Metrics server failed")
        })
    });

    // Wrap the thread handle in a tokio task
    let join_handle = tokio::spawn(async move {
        task.join().map_err(|payload| {
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| {
                    payload
                        .downcast_ref::<String>()
                        .map(String::as_str)
                })
                .unwrap_or("non-string panic payload");
            miette::miette!("Metrics server thread panicked: {message}")
        })?
    });

    Ok(join_handle)
}

/// Handles requests to the /metrics endpoint, rendering Prometheus metrics.
async fn metrics_handler(handle: PrometheusHandle) -> impl Responder {
    let metrics = handle.render();
    HttpResponse::Ok()
        .content_type("text/plain; version=0.0.4; charset=utf-8")
        .body(metrics)
}
