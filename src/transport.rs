//! Batches finished traces and sends them from a background thread. A dead or
//! slow MetrixWire API can never block or crash the host app: the queue is
//! bounded (drop-oldest), sends use a short timeout, every error is swallowed.

use crate::config::{Config, FLUSH_INTERVAL, MAX_BATCH, QUEUE_SIZE, SEND_TIMEOUT};
use crate::trace::TraceData;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) struct Transport {
    cfg: Config,
    queue: Mutex<VecDeque<TraceData>>,
    wake: Condvar,
    send: Mutex<()>,
    agent: OnceLock<ureq::Agent>,
}

impl Transport {
    pub fn new(cfg: Config) -> Transport {
        Transport {
            cfg,
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            send: Mutex::new(()),
            agent: OnceLock::new(),
        }
    }

    pub fn start(&'static self) {
        if !self.cfg.enabled {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("metrixwire".into())
            .spawn(move || loop {
                let ready = {
                    let q = match self.queue.lock() {
                        Ok(q) => q,
                        Err(p) => p.into_inner(),
                    };
                    let (q, _) = self
                        .wake
                        .wait_timeout_while(q, FLUSH_INTERVAL, |q| q.len() < MAX_BATCH)
                        .unwrap_or_else(|p| p.into_inner());
                    !q.is_empty()
                };
                if ready {
                    self.flush(None);
                }
            });
    }

    pub fn enqueue_lazy(&self, trace: TraceData) {
        if !self.cfg.enabled {
            return;
        }
        let mut q = match self.queue.lock() {
            Ok(q) => q,
            Err(p) => p.into_inner(),
        };
        if q.len() >= QUEUE_SIZE {
            q.pop_front(); // drop the oldest: monitoring never back-pressures the app
        }
        q.push_back(trace);
        if q.len() >= MAX_BATCH {
            self.wake.notify_one();
        }
    }

    /// Send everything queued, synchronously. `limit` bounds the total time —
    /// used right before the process exits, where a dead endpoint must not hold
    /// the exit up.
    pub fn flush(&self, limit: Option<Duration>) {
        let deadline = limit.map(|l| Instant::now() + l);
        loop {
            let batch: Vec<TraceData> = {
                let mut q = match self.queue.lock() {
                    Ok(q) => q,
                    Err(p) => p.into_inner(),
                };
                let n = q.len().min(MAX_BATCH);
                q.drain(..n).collect()
            };
            if batch.is_empty() {
                return;
            }
            let timeout = match deadline {
                Some(d) => match d.checked_duration_since(Instant::now()) {
                    Some(t) if !t.is_zero() => t.min(SEND_TIMEOUT),
                    _ => return,
                },
                None => SEND_TIMEOUT,
            };
            self.send(batch, timeout);
        }
    }

    fn send(&self, batch: Vec<TraceData>, timeout: Duration) {
        let _guard = self.send.lock();
        let traces: Vec<serde_json::Value> = batch.into_iter().map(TraceData::into_json).collect();
        let mut envelope = serde_json::json!({ "traces": traces });
        if !self.cfg.environment.is_empty() {
            envelope["environment"] = self.cfg.environment.clone().into();
        }
        let body = envelope.to_string();
        let agent = self.agent.get_or_init(|| {
            ureq::Agent::config_builder()
                .timeout_global(Some(SEND_TIMEOUT))
                .http_status_as_error(false)
                .build()
                .into()
        });
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = agent
                .post(&self.cfg.endpoint)
                .config()
                .timeout_global(Some(timeout))
                .build()
                .header("x-api-key", &self.cfg.api_key)
                .header("content-type", "application/json")
                .send(&body);
        }));
    }
}
