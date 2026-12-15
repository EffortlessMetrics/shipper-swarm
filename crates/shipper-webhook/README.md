# shipper-webhook

Build Shipper notifications and deliver them as generic JSON, Slack or
Discord payloads. Use the builders to inspect a message without making
a network request.

## Preview a success notification

```rust
use shipper_webhook::publish_success_payload;

let payload = publish_success_payload("demo", "1.2.3", "staging");
assert!(payload.success);
assert_eq!(payload.package.as_deref(), Some("demo"));
assert_eq!(payload.version.as_deref(), Some("1.2.3"));
assert_eq!(payload.registry.as_deref(), Some("staging"));
```

## Delivery

`send_webhook` blocks the caller. `send_webhook_async` returns a future
that the caller must await. Both take a `WebhookConfig` and a payload.
The default timeout is 30 seconds. A nonblank signing secret adds an
`X-Hub-Signature-256` header. Keep endpoint URLs, signing secrets and
sensitive error text out of shared logs.

In Shipper, an empty URL disables notifications. Treat a notification as
best effort and use retained release evidence to check publication status.
The configuration values `WebhookConfig` and `WebhookType` are defined in
`shipper_types::webhook` and re-exported by this crate.

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-webhook` to check the crate and its
documentation examples.

Licensed under MIT OR Apache-2.0.
