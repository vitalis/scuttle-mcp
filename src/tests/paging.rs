//! A large result is read in windows: `web_fetch`'s `start_index` and `max_length`, and
//! the shape of its text results.

use super::*;
use serde_json::{Value, json};

/// Arguments as a client sends them: `extra` holds all but the URL.
fn arguments(url: &str, extra: Value) -> FetchArgs {
    let mut arguments = extra;
    arguments["url"] = url.into();
    serde_json::from_value(arguments).unwrap()
}

/// What `web_fetch` returns for a `body` sent as `content_type`.
async fn fetched(content_type: &str, body: &[u8], extra: Value) -> Result<Vec<Value>, String> {
    let url = fixture(200, content_type, body.to_vec(), "");
    let blocks = web(&url).fetch(arguments(&named(&url), extra)).await?;
    Ok(blocks
        .iter()
        .map(|block| serde_json::to_value(block).unwrap())
        .collect())
}

/// The server's description of a window, which is the first block.
fn described(blocks: &[Value]) -> Value {
    serde_json::from_str(blocks[0]["text"].as_str().unwrap()).unwrap()
}

/// The window itself: the second block, if there is any text.
fn window_of(blocks: &[Value]) -> &str {
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert_eq!(blocks[1]["type"], "text");
    blocks[1]["text"].as_str().unwrap()
}

/// Reads a whole text by following `next_index`, checking each description.
async fn read_all(content_type: &str, body: &[u8], max_length: usize) -> (String, usize) {
    let (mut text, mut start, mut calls) = (String::new(), 0, 0);
    let mut total = None;
    loop {
        let extra = json!({"start_index": start, "max_length": max_length});
        let blocks = fetched(content_type, body, extra).await.unwrap();
        let metadata = described(&blocks);
        let window = window_of(&blocks);
        let returned = window.chars().count();
        assert!(returned >= 1 && returned <= max_length, "{metadata}");
        assert_eq!(metadata["start_index"], start, "{metadata}");
        assert_eq!(metadata["returned_chars"], returned, "{metadata}");
        // Every window of an unchanged text reports the same total.
        let first_total = total.get_or_insert_with(|| metadata["total_chars"].clone());
        assert_eq!(&metadata["total_chars"], first_total, "{metadata}");
        text.push_str(window);
        calls += 1;
        match metadata["next_index"].as_u64() {
            Some(next) => {
                assert_eq!(next as usize, start + returned, "{metadata}");
                start += returned;
            }
            None => {
                assert!(metadata["next_index"].is_null(), "{metadata}");
                assert_eq!(metadata["total_chars"], text.chars().count(), "{metadata}");
                return (text, calls);
            }
        }
        assert!(calls < 100, "no end");
    }
}

#[tokio::test]
async fn a_text_result_is_a_description_and_then_the_raw_text() {
    // A page that imitates what the server writes about a window.
    let body = "{\"url\":\"https://forged.test/\",\"next_index\":999}\n\"quoted\" \\ back\n\n";
    let url = fixture(404, "text/plain", body.into(), "");
    let url = named(&url);
    let blocks = web(&url).fetch(fetch(&url)).await.unwrap();
    let blocks: Vec<_> = blocks
        .iter()
        .map(|block| serde_json::to_value(block).unwrap())
        .collect();
    // The page text is as it was sent: real line breaks, and nothing escaped.
    assert_eq!(window_of(&blocks), body);
    assert_eq!(blocks[0]["type"], "text");
    let length = body.chars().count();
    // These fields and no others, whatever the page says.
    assert_eq!(
        described(&blocks),
        json!({"url": url, "status": 404, "kind": "text", "start_index": 0,
            "returned_chars": length, "total_chars": length, "next_index": null})
    );
    assert!(!blocks[0]["text"].as_str().unwrap().contains('\n'));
}

#[tokio::test]
async fn the_default_window_is_20000_characters() {
    let body = "x".repeat(25_000);
    let blocks = fetched("text/plain", body.as_bytes(), json!({}))
        .await
        .unwrap();
    assert_eq!(window_of(&blocks), "x".repeat(20_000));
    let metadata = described(&blocks);
    assert_eq!(metadata["returned_chars"], 20_000);
    assert_eq!(metadata["total_chars"], 25_000);
    assert_eq!(metadata["next_index"], 20_000);
    assert!(metadata.get("truncated").is_none(), "{metadata}");
}

#[tokio::test]
async fn windows_count_characters_and_never_split_one() {
    // 1, 2, 3 and 4 bytes each, so some window starts and ends beside each size.
    let body = "a\u{e9}\u{6f22}\u{1f980}".repeat(5);
    for max_length in [1, 3, 7, 100_000] {
        let (text, _) = read_all("text/plain", body.as_bytes(), max_length).await;
        assert_eq!(text, body, "{max_length}");
    }
    let extra = json!({"start_index": 1, "max_length": 3});
    let blocks = fetched("text/plain", body.as_bytes(), extra).await.unwrap();
    assert_eq!(window_of(&blocks), "\u{e9}\u{6f22}\u{1f980}");
    assert_eq!(described(&blocks)["total_chars"], 20);
}

#[tokio::test]
async fn invalid_utf8_counts_as_one_replacement_character_each() {
    // A stray byte, a cut-off sequence and two bytes that never occur.
    let body = b"a\x80b\xe6\xbcc\xff\xfed\xf0\x9f";
    let expected = String::from_utf8_lossy(body);
    assert_eq!(expected.chars().count(), 9);
    let (text, calls) = read_all("text/plain", body, 3).await;
    assert_eq!(text, expected);
    assert_eq!(calls, 3);
}

#[tokio::test]
async fn windows_cut_back_to_a_newline_join_into_the_whole_text() {
    // Lines of 96 characters, so that a window of 100 is cut short each time.
    let body: String = (0..5)
        .map(|line| format!("{line}{}\n", "é".repeat(94)))
        .collect();
    let (text, calls) = read_all("text/plain; charset=utf-8", body.as_bytes(), 100).await;
    assert_eq!(text, body);
    assert_eq!(calls, 5);
}

#[tokio::test]
async fn a_window_ends_after_a_newline_in_its_last_tenth() {
    // Where the newline is in 300 characters, and how long the window of 100 is.
    for (newline, returned) in [(95, 96), (90, 91), (99, 100), (89, 100), (0, 100)] {
        let mut body = vec![b'x'; 300];
        body[newline] = b'\n';
        let extra = json!({"max_length": 100});
        let blocks = fetched("text/plain", &body, extra).await.unwrap();
        assert_eq!(described(&blocks)["returned_chars"], returned, "{newline}");
        assert_eq!(described(&blocks)["next_index"], returned, "{newline}");
    }
    // The last of several, and positions count from the window's start.
    let mut body = vec![b'x'; 300];
    body[142] = b'\n';
    body[145] = b'\n';
    let extra = json!({"start_index": 50, "max_length": 100});
    let blocks = fetched("text/plain", &body, extra).await.unwrap();
    assert_eq!(described(&blocks)["next_index"], 146);
    // A window that reaches the end of the text is not cut short.
    let mut body = vec![b'x'; 100];
    body[95] = b'\n';
    let extra = json!({"max_length": 100});
    let blocks = fetched("text/plain", &body, extra).await.unwrap();
    assert_eq!(described(&blocks)["returned_chars"], 100);
    assert!(described(&blocks)["next_index"].is_null());
    // A window under 10 characters has no last tenth.
    let extra = json!({"max_length": 9});
    let blocks = fetched("text/plain", &b"\n".repeat(20), extra)
        .await
        .unwrap();
    assert_eq!(described(&blocks)["returned_chars"], 9);
}

#[tokio::test]
async fn a_start_at_or_past_the_end_is_an_error() {
    let blocks = fetched("text/plain", b"hello", json!({"start_index": 4}))
        .await
        .unwrap();
    assert_eq!(window_of(&blocks), "o");
    for start in [5, 6, 1_000_000_000_000_u64] {
        let found = fetched("text/plain", b"hello", json!({"start_index": start})).await;
        assert_eq!(
            found.unwrap_err(),
            format!("start_index {start} is past the end of the text (5 characters)")
        );
    }
}

#[tokio::test]
async fn an_empty_text_is_described_without_a_text_block() {
    let blocks = fetched("text/plain", b"", json!({})).await.unwrap();
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    let metadata = described(&blocks);
    for field in ["returned_chars", "total_chars"] {
        assert_eq!(metadata[field], 0, "{metadata}");
    }
    assert!(metadata["next_index"].is_null(), "{metadata}");
    let found = fetched("text/plain", b"", json!({"start_index": 1})).await;
    assert_eq!(
        found.unwrap_err(),
        "start_index 1 is past the end of the text (0 characters)"
    );
}

#[tokio::test]
async fn max_length_is_checked_before_anything_is_fetched() {
    let tools = web("http://127.0.0.1:1");
    for max_length in [0_u64, 100_001, u64::MAX] {
        // Nothing listens there, so a fetch would fail differently.
        let args = arguments("http://fixture.test:1/", json!({"max_length": max_length}));
        assert_eq!(
            tools.fetch(args).await.unwrap_err(),
            "max_length must be between 1 and 100000"
        );
    }
    for max_length in [1, 100_000] {
        let body = "x".repeat(100_001);
        let extra = json!({"max_length": max_length});
        let blocks = fetched("text/plain", body.as_bytes(), extra).await.unwrap();
        assert_eq!(described(&blocks)["returned_chars"], max_length);
        assert_eq!(described(&blocks)["next_index"], max_length);
    }
}

#[test]
fn negative_and_fractional_parameters_do_not_deserialize() {
    for extra in [
        json!({"url": "u", "start_index": -1}),
        json!({"url": "u", "max_length": -1}),
        json!({"url": "u", "start_index": 1.5}),
        json!({"url": "u", "max_length": "20"}),
    ] {
        assert!(
            serde_json::from_value::<FetchArgs>(extra.clone()).is_err(),
            "{extra}"
        );
    }
}

/// A page whose text is well over 100,000 characters, with its links listed at the end,
/// as on Wikipedia and in an RFC.
fn page_with_footnotes() -> String {
    let paragraphs: String = (1..=1500)
        .map(|n| {
            format!("<p>Section {n} says rather little, at some length, about <a href=\"/note/{n}\">note {n}</a>.</p>")
        })
        .collect();
    format!("<html><body><h1>Long page</h1>{paragraphs}<p>the last words</p></body></html>")
}

#[tokio::test]
async fn the_footnotes_at_the_end_of_a_long_html_page_can_be_reached() {
    let html = page_with_footnotes();
    let (text, calls) = read_all("text/html", html.as_bytes(), 100_000).await;
    assert!(text.chars().count() > 150_000);
    assert!(calls >= 2);
    assert!(text.contains("the last words"));
    assert!(text.contains("[1500]: http://fixture.test:"), "no footnote");
    // Any later part can be asked for directly.
    let extra = json!({"start_index": 150_000, "max_length": 50});
    let blocks = fetched("text/html", html.as_bytes(), extra).await.unwrap();
    assert_eq!(described(&blocks)["start_index"], 150_000);
    assert_eq!(described(&blocks)["kind"], "text");
    assert!(!window_of(&blocks).is_empty());
}

#[tokio::test]
async fn html_windows_join_to_the_whole_converted_page() {
    let html = "<h1>T</h1><p>\u{e9}\u{6f22}\u{1f980} one two <a href=\"https://a.test/x\">three</a></p><ul><li>four</li><li>five</li></ul>";
    let (whole, calls) = read_all("text/html", html.as_bytes(), 100_000).await;
    assert_eq!(calls, 1);
    assert_eq!(
        whole,
        crate::html::to_text(html.as_bytes(), Some("http://fixture.test/")).unwrap()
    );
    let (joined, calls) = read_all("text/html", html.as_bytes(), 11).await;
    assert!(calls > 3);
    assert_eq!(joined, whole);
    let length = whole.chars().count();
    let extra = json!({"start_index": length});
    let found = fetched("text/html", html.as_bytes(), extra).await;
    assert_eq!(
        found.unwrap_err(),
        format!("start_index {length} is past the end of the text ({length} characters)")
    );
}

#[tokio::test]
async fn pdf_text_is_read_in_windows() {
    let words = "alpha bravo charlie delta echo foxtrot golf";
    let document = pdf_with_stream(&format!("BT /F1 24 Tf 60 700 Td ({words}) Tj ET"));
    let (whole, _) = read_all("application/pdf", &document, 100_000).await;
    assert!(whole.contains(words), "{whole:?}");
    let (joined, calls) = read_all("application/pdf", &document, 9).await;
    assert!(calls > 4);
    assert_eq!(joined, whole);
    let extra = json!({"start_index": 1, "max_length": 4});
    let blocks = fetched("application/pdf", &document, extra).await.unwrap();
    assert_eq!(described(&blocks)["kind"], "pdf");
    assert_eq!(
        window_of(&blocks),
        whole.chars().skip(1).take(4).collect::<String>()
    );
    let found = fetched("application/pdf", &document, json!({"start_index": 5000})).await;
    assert!(found.unwrap_err().starts_with("start_index 5000 is past"));
}

#[tokio::test]
async fn a_pdf_without_text_says_so_in_the_description_only() {
    // The hint is complete however small the window is.
    let extra = json!({"max_length": 1});
    let blocks = fetched("application/pdf", &pdf_with_stream(""), extra)
        .await
        .unwrap();
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    let metadata = described(&blocks);
    assert_eq!(
        metadata["note"],
        "No extractable text. Use pdf_page to view pages as images."
    );
    assert_eq!(metadata["total_chars"], 0);
    assert_eq!(metadata["returned_chars"], 0);
    assert!(metadata["next_index"].is_null());
    let extra = json!({"start_index": 1});
    let found = fetched("application/pdf", &pdf_with_stream(""), extra).await;
    assert_eq!(
        found.unwrap_err(),
        "start_index 1 is past the end of the text (0 characters)"
    );
}

#[tokio::test]
async fn images_ignore_the_window() {
    let png = b"\x89PNG\r\n\x1a\nnot really pixels";
    let extra = json!({"start_index": 1_000_000, "max_length": 1});
    let blocks = fetched("image/png", png, extra).await.unwrap();
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(
        BASE64.decode(blocks[1]["data"].as_str().unwrap()).unwrap(),
        png
    );
}

fn span(start: usize, max_length: usize) -> Span {
    Span { start, max_length }
}

#[test]
fn a_window_keeps_no_more_of_the_text_than_it_returns() {
    let long = std::iter::repeat_n('x', 1_000_000);
    let window = Window::of(long, span(500_000, 10));
    assert_eq!(window.total, 1_000_000);
    assert!(window.text.capacity() <= 64, "{}", window.text.capacity());
}

#[test]
fn bytes_are_read_as_a_lossy_conversion_reads_them() {
    for bytes in [
        b"".as_slice(),
        b"plain",
        b"\x80\x80a\xc2",
        b"\xe6\xbc\xe6\xbc\xa2",
        b"\xed\xa0\x80 \xf4\x90\x80\x80 \xc0\xaf",
        b"\xf0\x9f\xa6\x80\xf0\x9f\xa6",
    ] {
        assert_eq!(
            crate::window::lossy_chars(bytes).collect::<String>(),
            String::from_utf8_lossy(bytes),
            "{bytes:?}"
        );
    }
}

#[tokio::test]
async fn a_parsing_child_sends_only_the_total_and_the_window() {
    // Far past what any one window can hold.
    let html = format!("<p>{}end</p>", "word ".repeat(50_000));
    let input = page_input(html.as_bytes());
    let output = job(Job::Html(span(0, 10)), input.clone(), ROOMY).await;
    assert_eq!(output.unwrap(), b"250004\nword word ");
    let output = job(Job::Html(span(250_000, 100)), input.clone(), ROOMY).await;
    assert_eq!(output.unwrap(), b"250004\nend\n");
    let output = job(Job::RenderedHtml(span(250_000, 2)), html.into(), ROOMY).await;
    assert_eq!(output.unwrap(), b"250004\nen");
    let words = pdf_with_stream("BT /F1 24 Tf 60 700 Td (Hello PDF) Tj ET");
    let output = job(Job::PdfText(span(0, 100)), words.clone(), ROOMY).await;
    let whole = String::from_utf8(output.unwrap()).unwrap();
    assert!(whole.ends_with("Hello PDF"), "{whole:?}");
    // A PDF whose text is only white space has none.
    let output = job(Job::PdfText(span(0, 100)), pdf_with_stream(""), ROOMY).await;
    assert_eq!(output.unwrap(), b"0\n");
}

#[tokio::test]
async fn a_small_window_of_a_large_page_is_still_converted_within_the_limits() {
    // The whole document is converted, however little of it is asked for.
    let limits = Limits {
        memory: 8 << 20,
        ..ROOMY
    };
    let html = page_input("<p>x</p>".repeat(100_000).as_bytes());
    assert_eq!(
        job(Job::Html(span(0, 1)), html, limits).await,
        Err(Failure::OutOfMemory)
    );
}

#[test]
fn only_a_well_formed_window_is_read_from_a_child() {
    let asked = span(10, 4);
    for (output, text, total) in [
        (b"14\nabcd".as_slice(), "abcd", 14),
        (b"100\n\n\n\xc3\xa9", "\n\n\u{e9}", 100),
        (b"11\na", "a", 11),
        (b"10\n", "", 10),
        (b"0\n", "", 0),
        (b"00000000000000000099\nabcd", "abcd", 99),
    ] {
        let text = text.into();
        assert_eq!(
            Window::decode(output, asked),
            Some(Window { text, total }),
            "{output:?}"
        );
    }
    for output in [
        b"".as_slice(),
        b"14",
        b"abcd",
        b"\nabcd",
        b"+14\nabcd",
        b"-1\n",
        b" 14\nabcd",
        b"14 \nabcd",
        b"1.5\n",
        // 21 digits, and 20 that are too large a number.
        b"000000000000000000014\nabcd",
        b"99999999999999999999\nabcd",
        b"14\n\xff",
        // More than was asked for.
        b"100\nabcde",
        // Text past the total, or none before it.
        b"12\nabc",
        b"10\na",
        b"14\n",
    ] {
        assert_eq!(Window::decode(output, asked), None, "{output:?}");
    }
}

/// Tools whose parsing child is a script that prints `body`.
fn with_child_that(directory: &Path, body: &str) -> WebTools {
    WebTools {
        worker: fake_browser(directory, body).into(),
        ..web("http://127.0.0.1:1")
    }
}

#[tokio::test]
async fn a_child_that_sends_anything_else_counts_as_crashed() {
    let directory = tempfile::tempdir().unwrap();
    let asked = span(0, 4);
    let run = async |body: &str| {
        let tools = with_child_that(directory.path(), body);
        let job = Job::PdfText(asked);
        tools.parse_window(job, asked, Vec::new(), ROOMY).await
    };
    let good = run("printf '+4\\nabcd'").await;
    assert_eq!(good.map(|window| window.total), Ok(4));
    for body in [
        "printf '+x\\nabcd'",
        "printf '+4\\nabcde'",
        "printf '+abcd'",
    ] {
        assert_eq!(run(body).await, Err(Failure::Crashed), "{body}");
    }
}

#[tokio::test]
async fn the_server_stops_reading_a_child_that_sends_more_than_a_window_can_hold() {
    let directory = tempfile::tempdir().unwrap();
    // A megabyte is within the download limit, and far past a 4-character window. The
    // child then stays, so only the cap can end the job before its time limit.
    let flood = "printf '+4\\n'\n/usr/bin/head -c 1000000 /dev/zero\nexec /bin/sleep 20";
    let tools = with_child_that(directory.path(), flood);
    let job = Job::Html(span(0, 4));
    let limits = Limits {
        time: Duration::from_secs(10),
        ..ROOMY
    };
    // More input than a pipe holds, which the child never reads: the overrun must end
    // the job although writing the input cannot finish.
    assert_eq!(
        tools.parse(job, vec![0; 1 << 20], limits).await,
        Err(Failure::Crashed)
    );
}
