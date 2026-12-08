# VartaDB Benchmarks

Run the reproducible P1 benchmark harness in release mode:

```sh
cargo run --release --example p1_bench -p varta-core
```

See [VartaDB_PRD.md](../VartaDB_PRD.md) Section 11 for the full reference-host methodology (1M documents ~1 KiB, 60s warmup, 180s measurement × 3 trials, 60-minute mixed soak test).
