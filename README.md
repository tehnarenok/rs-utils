# rs-utils

## JSON Formatter for `tracing`

A configurable JSON event formatter for Rust's [`tracing`](https://docs.rs/tracing) ecosystem.

It supports:

- configurable field names;
- nested or root-level event fields;
- Rust source and thread metadata;
- current-span and full span-hierarchy output;
- extracting fields such as `request_id` from spans;
- constant fields on every event;
- compact and pretty-printed JSON.

### Usage

```rust
use tracing::info;
use tracing_subscriber::fmt::format::JsonFields;

use your_crate_name::JsonFormatter;

fn main() {
    tracing_subscriber::fmt()
        .fmt_fields(JsonFields::new())
        .with_ansi(false)
        .event_format(JsonFormatter::new())
        .init();

    info!(request_id = "req-42", "request completed");
}
