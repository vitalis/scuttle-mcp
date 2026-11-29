//! How many `web_fetch`, `pdf_page` and `web_search` calls may wait for their turn.
use super::*;
use std::{future::Future, pin::Pin};

const FULL: &str = "Too many requests are waiting";

type Call = Pin<Box<dyn Future<Output = Result<Vec<ContentBlock>, String>> + Send>>;

/// One call of each tool in turn, to a listener that never answers.
fn call(tools: &WebTools, url: &str, number: usize) -> Call {
    let (tools, url) = (tools.clone(), url.to_owned());
    if number.is_multiple_of(2) {
        Box::pin(async move { tools.fetch(fetch(&url)).await })
    } else {
        Box::pin(async move { tools.pdf_page_image(page(&url, 1)).await })
    }
}

/// Runs `call` until it has to wait. Taking a place in line happens before that.
async fn start(call: &mut Call) -> Option<Result<Vec<ContentBlock>, String>> {
    tokio::time::timeout(Duration::ZERO, call).await.ok()
}

async fn assert_refused(mut call: Call) {
    let refused = tokio::time::timeout(Duration::from_secs(5), &mut call)
        .await
        .expect("the call waited instead of being refused");
    assert_eq!(refused.err().as_deref(), Some(FULL));
}

#[tokio::test]
async fn a_full_line_refuses_further_calls_until_a_place_is_freed() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{FIXTURE_HOST}:{}/",
        silent.local_addr().unwrap().port()
    );
    let search_url = fixture(200, "application/json", br#"{"results":[]}"#.to_vec(), "");
    let tools = web(&search_url);
    // 8 in progress and 32 waiting.
    let mut admitted = Vec::new();
    for number in 0..40 {
        let mut next = call(&tools, &url, number);
        let done = start(&mut next).await;
        assert!(done.is_none(), "call {number} ended: {done:?}");
        admitted.push(next);
    }
    for number in 0..2 {
        assert_refused(call(&tools, &url, number)).await;
    }
    // Search never waits in this line.
    assert_eq!(tools.search(search("x", None)).await.unwrap(), "[]");
    // A call that gives up frees its place, whether it was waiting or in progress, and
    // that frees one place only.
    for given_up in [39, 0] {
        drop(admitted.remove(given_up));
        let mut next = call(&tools, &url, 0);
        let done = start(&mut next).await;
        assert!(done.is_none(), "no place after {given_up}: {done:?}");
        admitted.push(next);
        assert_refused(call(&tools, &url, 1)).await;
    }
}

#[tokio::test]
async fn cancelling_a_waiting_call_frees_its_place() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{FIXTURE_HOST}:{}/",
        silent.local_addr().unwrap().port()
    );
    let tools = web("http://127.0.0.1:1");
    let mut admitted = Vec::new();
    for number in 0..39 {
        let mut next = call(&tools, &url, number);
        assert!(start(&mut next).await.is_none());
        admitted.push(next);
    }
    // The last place in line goes to a call the client then cancels.
    let cancelled = CancellationToken::new();
    let mut last = Box::pin(tools.web_fetch(Parameters(fetch(&url)), cancelled.clone()));
    assert!(
        tokio::time::timeout(Duration::ZERO, &mut last)
            .await
            .is_err()
    );
    assert_refused(call(&tools, &url, 0)).await;
    cancelled.cancel();
    let reply = serde_json::to_string(&last.await).unwrap();
    assert!(reply.contains("cancelled"), "{reply}");
    let mut next = call(&tools, &url, 0);
    let done = start(&mut next).await;
    assert!(done.is_none(), "{done:?}");
}

fn searching(tools: &WebTools) -> Call {
    let tools = tools.clone();
    Box::pin(async move {
        let found = tools.search(search("x", None)).await?;
        Ok(vec![ContentBlock::text(found)])
    })
}

/// A search service that accepts connections and never answers, with how many it has.
fn silent_service() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/search", listener.local_addr().unwrap());
    let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (count, mut held) = (open.clone(), Vec::new());
    thread::spawn(move || {
        for stream in listener.incoming() {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            held.push(stream.unwrap()); // Never answered.
        }
    });
    (url, open)
}

#[tokio::test]
async fn a_full_search_line_refuses_further_searches_only() {
    let (url, _) = silent_service();
    let tools = web(&url);
    // 4 in progress and 32 waiting.
    let mut admitted = Vec::new();
    for number in 0..36 {
        let mut next = searching(&tools);
        let done = start(&mut next).await;
        assert!(done.is_none(), "search {number} ended: {done:?}");
        admitted.push(next);
    }
    assert_refused(searching(&tools)).await;
    // Fetches have a line of their own.
    let mut fetching = call(&tools, &named(&url), 0);
    let done = start(&mut fetching).await;
    assert!(done.is_none(), "{done:?}");
    // A search that gives up frees one place only, waiting or in progress.
    for given_up in [35, 0] {
        drop(admitted.remove(given_up));
        let mut next = searching(&tools);
        let done = start(&mut next).await;
        assert!(done.is_none(), "no place after {given_up}: {done:?}");
        admitted.push(next);
        assert_refused(searching(&tools)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_few_searches_run_at_once() {
    let (url, open) = silent_service();
    let tools = web(&url);
    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..10 {
        let call = searching(&tools);
        calls.spawn(async move { drop(call.await) });
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(open.load(std::sync::atomic::Ordering::SeqCst), 4);
}
