# VartaAdmin — phpMyAdmin-style Web Console for VartaDB

`varta-admin` is a standalone Rust + Axum web application that provides a phpMyAdmin-style browser interface on top of an embedded `varta-core` VartaDB engine.

## Features

- **Collections Explorer:** Sidebar listing all collections with live document counts.
- **Browse & Filter:** Paginated data grid with VQL `where` filtering, inline **Edit**, **Delete**, and **Insert Document**.
- **Structure & Indexes:** View existing indexes and create new secondary indexes (`create index <collection>.<field>`).
- **VQL Console:** Interactive VQL query editor with parameterized JSON input, quick snippets (`join`, `group_by`, `agg`, `explain`), and **Table / JSON** output toggle.
- **Engine Status & CDC:** Live `EngineMetrics`, manual checkpoint trigger, and Change Data Capture (`CDC`) event stream.
- **Demo Dataset:** Automatically seeds `users`, `products`, and `orders` collections on startup (disable with `--no-seed`).

## Quick Start

### In-Memory Mode (Zero Config)

```sh
cargo run -p varta-admin
```

Open **http://127.0.0.1:8090** in your browser.

### Disk Mode (Persistent & Encrypted)

```sh
cargo run -p varta-cli -- init --data-dir ./varta_data --key-file ./varta.key
cargo run -p varta-admin -- --data-dir ./varta_data --key-file ./varta.key --bind 127.0.0.1:8090
```
