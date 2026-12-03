# MetrixWire (Rust)

Zero-config APM SDK for **Rust 1.80+**. Add the crate and one line on your
router, set your API key, and every request, SQL query, transaction and panic
is traced automatically. There is **no manual span API**. Non-blocking: if the
MetrixWire endpoint is down, your app keeps running normally.

## Install

```bash
cargo add metrixwire --features axum      # or: tower, actix
```

## Usage

Rust has no runtime hook to attach an agent to, so the floor is one line where
your server is built. Everything else is automatic.

```rust
// axum — Router::layer runs after routing, so traces carry the route (GET /users/{id})
let app = Router::new()
    .route("/users/{id}", get(user))
    .layer(metrixwire::layer());

// actix-web (feature "actix")
App::new().wrap(metrixwire::actix())

// tonic, hyper or any tower server (feature "tower")
Server::builder().layer(metrixwire::layer())
```

```bash
export METRIXWIRE_KEY=mw_your_key
cargo run
```

## What is traced

| What | Traced automatically | How |
|---|---|---|
| **axum** (feature `axum`) | ✅ | Route from `MatchedPath`, status, response size (counted as the body streams). |
| **actix-web** (feature `actix`) | ✅ | Route from the matched resource pattern. |
| **tonic / hyper / any tower server** (feature `tower`) | ✅ | gRPC calls are named `GRPC /pkg.Service/Method`; `Unknown`, `Unimplemented`, `Internal`, `Unavailable` and `DataLoss` mark the trace as an error. |
| **sqlx · SeaORM** | ✅ | sqlx reports every statement as a `tracing` event; the SDK reads it — `db_query` spans with SQL, timing and `rowCount`, and transactions. No feature needed. |
| **Diesel** (feature `diesel`) | ✅ | Installed as Diesel's default instrumentation, so every new connection reports its queries and transactions. Bound values are never sent. |
| **Outbound HTTP — reqwest** (feature `reqwest`) | one line | See below. |
| **Panics** | ✅ | Recorded with the panic site and the application frames, then re-raised — your program behaves exactly as before. |

Each trace also records the memory the request allocated (`memoryMb`) — the
signals the MetrixWire detectors key on (`n_plus_one_query`, `slow_db_query`,
`large_result_set`, `long_transaction`, `slow_endpoint`,
`large_response_payload`, `memory_spike`, `unhandled_exception`, …).

### Your logs stay yours

You keep owning the global `tracing` subscriber. Each request is polled with a
forwarding dispatcher that hands every span and event on to the subscriber
that was in place, so your logs are exactly as before, and reads sqlx's
`sqlx::query` events on the way.

If you use **tracing-opentelemetry** or **tracing-error**, which need to reach
your registry directly, enable the `subscriber` feature and add the layer to
your subscriber instead; the forwarding dispatcher is then not used. Your
filter must let `sqlx::query` through at DEBUG:

```rust
tracing_subscriber::registry()
    .with(EnvFilter::new("info,sqlx::query=debug"))
    .with(tracing_subscriber::fmt::layer())
    .with(metrixwire::tracing_layer())
    .init();
```

### Outbound HTTP (reqwest)

reqwest reports nothing on its own, so add the middleware where the client is
built:

```rust
let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
    .with(metrixwire::reqwest::Middleware)
    .build();
```

`http_call` spans carry the URL (query string and credentials stripped) and
the status code.

### Memory

Enable the `global-allocator` feature and every allocation is counted: a
request is charged what it allocates while it runs, accurate even with many
requests in flight. If you already use a custom allocator, wrap it instead:

```rust
#[global_allocator]
static ALLOC: metrixwire::CountingAllocator<mimalloc::MiMalloc> =
    metrixwire::CountingAllocator::new(mimalloc::MiMalloc);
```

Without either, the growth of the process's resident memory over the request
is used (Linux, macOS), which is best-effort.

## Configuration

| Env var | Default | Meaning |
|---|---|---|
| `METRIXWIRE_KEY` | *(none)* | Your project API key. **Required** — without it the SDK stays disabled (with a warning). |
| `METRIXWIRE_ENDPOINT` | `https://metrixwire.com/ingest` | Ingest URL. A base URL is fine — `/ingest` is appended if missing. Only needed for a self-hosted instance — the default is MetrixWire. |
| `METRIXWIRE_ENABLED` | `true` | Master switch. Set to `false` to disable entirely. |
| `METRIXWIRE_ENVIRONMENT` | *(none)* | Free-form label for where the app runs (`production`, `staging`, a client's name…). Data and issues are then kept per environment. |
| `METRIXWIRE_VISITOR` | `on` | Set to `off` to stop forwarding visitor details (device, language, location headers). The IP address is never stored. |

## Non-blocking behavior

- Traces are batched and sent from a background thread (every ~5s, or as soon
  as ~20 are queued) with a 3s timeout.
- The queue is bounded and drops the oldest under pressure — monitoring never
  back-pressures your app.
- **All** transport and instrumentation errors are swallowed.
- Queued traces are flushed (for at most 3s) when the process exits normally.

## Limitations

- Work a handler moves off its own task is not tied to the request:
  `tokio::spawn`, `spawn_blocking` and actix's `web::block` — so call Diesel
  inline, or keep the query on the request's task to have it traced.
- sqlx sends `BEGIN` without reporting it, so a sqlx transaction is measured
  from its first statement (Diesel reports both ends).
- sqlx must report statements: they are on by default; turning them off with
  `log_statements(LevelFilter::Off)`, or compiling `tracing` with a static
  max level below DEBUG (`release_max_level_info`), hides queries.
- Source locations need line tables, so they appear in debug builds only.
- tokio-postgres used directly is not covered (it reports nothing).

## Development

```bash
cd sdks/rust
cargo test --all-features
```

The demos in `apps/demos/rust` use this checkout through a path dependency.
