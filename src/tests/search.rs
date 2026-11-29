//! Where the search query may go when the search service redirects.
use super::*;
use std::sync::{Arc, Mutex};

const REFUSED: &str = "The search service redirected to another origin";
const RESULTS: &str = r#"{"results":[]}"#;

type Seen = Arc<Mutex<Vec<String>>>;

fn redirect(status: u16, location: &str) -> (u16, String, String) {
    (status, format!("Location: {location}\r\n"), String::new())
}

fn results() -> (u16, String, String) {
    (200, String::new(), RESULTS.into())
}

/// A search service whose first answer is a redirect to `first(its own port)`. `/hop`
/// redirects on to `second`, and every other path has results.
fn redirecting(first: impl Fn(u16) -> String + Send + 'static, second: String) -> (u16, Seen) {
    let own = Arc::new(std::sync::OnceLock::new());
    let port = own.clone();
    let location = move || first(*port.get().unwrap());
    let (port, seen) = recording_site(move |path| match path {
        path if path.starts_with("/search?") => redirect(302, &location()),
        "/hop" => redirect(302, &second),
        _ => results(),
    });
    own.set(port).unwrap();
    (port, seen)
}

async fn search_at(endpoint: &str) -> Result<String, String> {
    guarded(endpoint).search(search("secret", None)).await
}

fn count(seen: &Seen) -> usize {
    seen.lock().unwrap().len()
}

#[tokio::test]
async fn redirects_within_the_endpoint_origin_are_followed() {
    for host in ["127.0.0.1", "localhost"] {
        for status in [301, 302, 303, 307, 308] {
            let own = Arc::new(std::sync::OnceLock::new());
            let later = own.clone();
            // A relative redirect, then an absolute one that spells out the origin.
            let (port, seen) = recording_site(move |path| match path {
                path if path.starts_with("/search?") => redirect(status, "/relative"),
                "/relative" => redirect(
                    status,
                    &format!("HTTP://{host}:{}/absolute", later.get().unwrap()),
                ),
                _ => results(),
            });
            own.set(port).unwrap();
            let found = search_at(&format!("http://{host}:{port}/search")).await;
            assert_eq!(found.as_deref(), Ok("[]"), "{host} {status}");
            assert_eq!(seen.lock().unwrap()[1..], ["/relative", "/absolute"]);
        }
    }
}

/// Searches `endpoint` and requires the redirect to be refused with nothing arriving at
/// `target`, which `seen` records. Then, as the control, searches `target` itself to
/// show that a request there would have been recorded.
async fn assert_never_reached(endpoint: &str, expected_here: usize, target: &str, seen: &Seen) {
    let before = count(seen);
    let found = search_at(endpoint).await;
    let arrived = count(seen) - before;
    assert_eq!(arrived, expected_here, "{endpoint} -> {target}: {found:?}");
    assert_eq!(found, Err(REFUSED.into()), "{endpoint} -> {target}");
    let before = count(seen);
    let _ = search_at(target).await;
    assert!(count(seen) > before, "control: {target} was not recorded");
}

#[tokio::test]
async fn redirects_to_another_port_are_refused() {
    let (other, other_seen) = recording_site(|_| results());
    let target = format!("http://127.0.0.1:{other}/elsewhere");
    for location in [target.clone(), format!("//127.0.0.1:{other}/elsewhere")] {
        let first = location.clone();
        let (port, _) = redirecting(move |_| first.clone(), String::new());
        let endpoint = format!("http://127.0.0.1:{port}/search");
        assert_never_reached(&endpoint, 0, &target, &other_seen).await;
    }
    // The endpoint's own host and port as user information do not make it the same.
    let (port, _) = redirecting(
        move |own| format!("http://127.0.0.1:{own}@127.0.0.1:{other}/elsewhere"),
        String::new(),
    );
    let endpoint = format!("http://127.0.0.1:{port}/search");
    assert_never_reached(&endpoint, 0, &target, &other_seen).await;
}

#[tokio::test]
async fn a_later_redirect_to_another_origin_is_refused() {
    let (other, other_seen) = recording_site(|_| results());
    let target = format!("http://127.0.0.1:{other}/elsewhere");
    let (port, seen) = redirecting(|_| "/hop".into(), target.clone());
    let endpoint = format!("http://127.0.0.1:{port}/search");
    assert_never_reached(&endpoint, 0, &target, &other_seen).await;
    assert_eq!(count(&seen), 2, "the same-origin hop was not followed");
}

/// The other name or scheme leads to the same listener, so only the origin differs.
#[tokio::test]
async fn redirects_to_another_host_or_scheme_are_refused() {
    for (host, scheme, other_host) in [
        ("127.0.0.1", "http", "localhost"),
        ("localhost", "http", "127.0.0.1"),
        ("127.0.0.1", "https", "127.0.0.1"),
    ] {
        let (port, seen) = redirecting(
            move |own| format!("{scheme}://{other_host}:{own}/elsewhere"),
            String::new(),
        );
        let endpoint = format!("http://{host}:{port}/search");
        let target = format!("{scheme}://{other_host}:{port}/elsewhere");
        // One arrival: the search itself, and nothing for the redirect.
        assert_never_reached(&endpoint, 1, &target, &seen).await;
    }
}

#[tokio::test]
async fn search_redirects_stop_after_five() {
    let hops = std::sync::atomic::AtomicUsize::new(0);
    let (port, seen) = recording_site(move |_| {
        // Ends eventually, so a missing limit fails the assertion instead of looping.
        if hops.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 20 {
            redirect(302, "/again")
        } else {
            results()
        }
    });
    let found = search_at(&format!("http://127.0.0.1:{port}/search")).await;
    assert!(found.is_err(), "{found:?}");
    assert_eq!(count(&seen), 6);
}

/// The endpoint may be on another machine, so nothing a client sees calls it local.
#[tokio::test]
async fn the_search_service_is_not_described_as_local() {
    // Nothing listens on port 1.
    assert_eq!(
        search_at("http://127.0.0.1:1/search").await,
        Err("Could not reach the search service".into())
    );
    let description = WebTools::tool_router()
        .list_all()
        .into_iter()
        .find(|tool| tool.name == "web_search")
        .and_then(|tool| tool.description)
        .expect("web_search has a description");
    assert!(description.contains("SearXNG"), "{description}");
    assert!(!description.contains("local"), "{description}");
}
