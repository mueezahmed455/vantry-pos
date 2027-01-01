# vantry-pos

[![CI](https://github.com/mueezahmed455/vantry-pos/actions/workflows/ci.yml/badge.svg)](https://github.com/mueezahmed455/vantry-pos/actions/workflows/ci.yml)

Offline-first UK retail POS checkout core written in pure Rust (`std` only, zero external crates, edition 2024).

## Implemented

- **Exact integer pence & UK VAT math** (`src/vat.rs`): `VatRate::{Zero, Reduced, Standard}` (0%, 5%, 20%) with integer half-up rounding in `i128` (`(mag * bps + 5_000) / 10_000`), symmetrical for refunds, zero floats.
- **Basket & checkout engine** (`src/pos.rs`): barcode lookup, quantity updates, line-item net discounts, refunds, Challenge-25 age-restricted checkout gate (`VerifiedId`, `VisuallyOver25`, `Refused`) with immutable timestamped compliance events, and split-tender payment (cash with exact change + card, rejecting underpayment and card overpayment).
- **ESC/POS receipt encoder** (`src/escpos.rs`): binary ESC/POS command output (`ESC @` init, `ESC E` bold, `ESC a` alignment, `GS V` partial cut), ASCII-safe 42-column thermal layout, Challenge-25 note, and UK VAT breakdown.
- **Offline append-only journal** (`src/journal.rs`): CRC32-framed JSON-lines log (`<crc32hex> <json>\n`) synced to disk via `sync_data()`, reloadable with zero network dependency and rejecting corrupt or malformed frames.

## Scope Note

This crate is the core domain and persistence engine only. A Tauri 2 desktop UI, SQLite WAL storage adapter, and live USB/serial printer and barcode-scanner hardware I/O are future adapters outside this crate.

## Usage

```sh
cargo run                        # runs demo with a temporary journal file
cargo run -- /path/to/pos.jsonl  # appends to a specific journal file
cargo test
cargo clippy --all-targets -- -D warnings
```
