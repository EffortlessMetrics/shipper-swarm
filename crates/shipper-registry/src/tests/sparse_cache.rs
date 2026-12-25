//! Run both public clients against the same on-disk fragments and real conditional requests.

use std::path::Path;

use shipper_types::Registry;
use tiny_http::{Header, Request, Response, StatusCode};

use crate::test_server::with_multi_server;
use crate::{HttpRegistryClient, RegistryClient, RegistryPolicy};

const PRESENT: &str = r#"{"name":"demo","vers":"1.0.0"}"#;
const ABSENT: &str = r#"{"name":"demo","vers":"0.9.0"}"#;
const REVISION: &str = r#""revision-1""#;

#[derive(Clone, Copy)]
enum Client {
    Registry,
    Http,
}

impl Client {
    fn visible(self, base: &str, cache: &Path) -> bool {
        self.observe(base, cache).expect("index observation")
    }

    fn observe(self, base: &str, cache: &Path) -> anyhow::Result<bool> {
        let policy = RegistryPolicy::rehearsal();
        match self {
            Self::Registry => {
                let registry = Registry {
                    name: "candidate".into(),
                    api_base: base.into(),
                    index_base: Some(base.into()),
                };
                RegistryClient::with_policy(registry, policy)
                    .expect("registry client")
                    .with_cache_dir(cache.to_owned())
                    .check_index_visibility("demo", "1.0.0")
            }
            Self::Http => {
                let body = HttpRegistryClient::with_policy(base, policy)
                    .expect("HTTP client")
                    .with_cache_dir(cache.to_owned())
                    .fetch_sparse_index_file(base, "demo")?;
                assert!(matches!(body.as_str(), PRESENT | ABSENT));
                Ok(body == PRESENT)
            }
        }
    }
}

fn validator(request: &Request) -> Option<&str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv("If-None-Match"))
        .map(|h| h.value.as_str())
}

fn serve(request: Request, body: &str) {
    if validator(&request) == Some(REVISION) {
        request
            .respond(Response::empty(StatusCode(304)))
            .expect("304");
    } else {
        request
            .respond(
                Response::from_string(body)
                    .with_header(Header::from_bytes("ETag", REVISION).expect("ETag")),
            )
            .expect("200");
    }
}

fn separate_indexes(client: Client) {
    let cache = tempfile::tempdir().expect("cache");
    let (first, positive) = with_multi_server(|n, request| {
        assert_eq!(validator(&request), (n == 1).then_some(REVISION));
        serve(request, PRESENT);
    });
    let (second, negative) = with_multi_server(|_, request| {
        assert_eq!(
            validator(&request),
            None,
            "leaked another index's validator"
        );
        serve(request, ABSENT);
    });
    assert!(client.visible(&first, cache.path()));
    assert!(client.visible(&first, cache.path()));
    assert!(!client.visible(&second, cache.path()));
    assert!(!client.visible(&format!("{second}/mirror"), cache.path()));
    positive.assert_requests(2);
    assert_eq!(negative.paths(), ["/de/mo/demo", "/mirror/de/mo/demo"]);
}

#[test]
fn registry_cache_is_specific_to_the_index_url() {
    separate_indexes(Client::Registry);
}

#[test]
fn http_cache_is_specific_to_the_index_url() {
    separate_indexes(Client::Http);
}

#[test]
fn swapped_body_or_validator_requires_a_fresh_request() {
    for client in [Client::Registry, Client::Http] {
        let cache = tempfile::tempdir().expect("cache");
        let path = cache.path().join("de/mo/demo");
        let (base, server) = with_multi_server(|_, request| {
            assert_eq!(validator(&request), None);
            serve(request, ABSENT);
        });
        assert!(!client.visible(&base, cache.path()));
        std::fs::write(&path, PRESENT).expect("replace fragment");
        assert!(!client.visible(&base, cache.path()));
        std::fs::write(path.with_extension("etag"), r#""other""#).expect("replace validator");
        assert!(!client.visible(&base, cache.path()));
        server.assert_requests(3);
    }
}

#[test]
fn a_304_uses_the_snapshot_that_supplied_the_validator() {
    for client in [Client::Registry, Client::Http] {
        let cache = tempfile::tempdir().expect("cache");
        let directory = cache.path().to_owned();
        let (base, server) = with_multi_server(move |n, request| {
            assert_eq!(validator(&request), (n == 1).then_some(REVISION));
            if n == 1 {
                // A concurrent fetch wins the write race with a *valid*
                // replacement. Revalidating files after the 304 is too late.
                let host = request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Host"))
                    .expect("host")
                    .value
                    .as_str();
                let url = format!("http://{host}{}", request.url());
                let entry = crate::sparse_cache::SparseCache::new(&directory, "de/mo/demo", &url);
                assert_eq!(entry.load().expect("original snapshot").etag, REVISION);
                entry.store(PRESENT, Some(r#""revision-2""#));
                assert_eq!(entry.load().expect("replacement").content, PRESENT);
            }
            serve(request, ABSENT);
        });
        assert!(!client.visible(&base, cache.path()));
        assert!(!client.visible(&base, cache.path()));
        // The registry observer also refreshes a cached negative before proving absence.
        server.assert_requests(match client {
            Client::Registry => 3,
            Client::Http => 2,
        });
    }
}

#[test]
fn legacy_and_truncated_cache_entries_cannot_supply_a_304() {
    let cache = tempfile::tempdir().expect("cache");
    let path = cache.path().join("de/mo/demo");
    std::fs::create_dir_all(path.parent().expect("parent")).expect("cache directory");
    std::fs::write(&path, PRESENT).expect("legacy fragment");
    std::fs::write(path.with_extension("etag"), REVISION).expect("legacy validator");
    let (base, server) = with_multi_server(|_, request| {
        assert_eq!(validator(&request), None);
        request
            .respond(Response::empty(StatusCode(304)))
            .expect("304");
    });
    for truncated in [false, true] {
        if truncated {
            std::fs::write(path.with_extension("etag.sha256"), [0; 12]).expect("torn binding");
        }
        for client in [Client::Registry, Client::Http] {
            assert!(client.observe(&base, cache.path()).is_err());
        }
    }
    server.assert_requests(4);
}

#[test]
fn untagged_or_invalid_responses_clear_previous_validators() {
    for tag in [None, Some("*"), Some(r#""one", "two""#)] {
        let cache = tempfile::tempdir().expect("cache");
        let (base, server) = with_multi_server(move |n, request| {
            assert_eq!(validator(&request), (n == 1).then_some(REVISION));
            if n == 1 {
                let mut response = Response::from_string(PRESENT);
                if let Some(value) = tag {
                    response.add_header(Header::from_bytes("ETag", value).expect("header"));
                }
                request.respond(response).expect("updated response");
            } else {
                serve(request, PRESENT);
            }
        });
        // Keep the same bytes. The old validator must still be discarded.
        assert!(Client::Registry.visible(&base, cache.path()));
        assert!(Client::Http.visible(&base, cache.path()));
        assert!(Client::Registry.visible(&base, cache.path()));
        server.assert_requests(3);
    }
}

#[test]
fn failed_cache_writes_preserve_the_fresh_observation() {
    for blocked in ["demo", "demo.etag", "demo.etag.sha256"] {
        let cache = tempfile::tempdir().expect("cache");
        std::fs::create_dir_all(cache.path().join("de/mo").join(blocked)).expect("block write");
        let (base, server) = with_multi_server(|n, request| {
            assert_eq!(validator(&request), None);
            serve(request, if n == 0 { PRESENT } else { ABSENT });
        });
        assert!(Client::Registry.visible(&base, cache.path()));
        assert!(!Client::Http.visible(&base, cache.path()));
        server.assert_requests(2);
    }
}
