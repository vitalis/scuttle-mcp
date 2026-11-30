# Tools

A failed call returns an MCP tool result with `isError: true` and a short message. Content from the web is untrusted.

URLs must use `http` or `https` and must not contain a user name or password.

## web_search

| Parameter | Type | Required | Rules |
|---|---|---|---|
| `query` | string | yes | 1 to 2000 characters after trimming spaces |
| `max_results` | integer | no | 1 to 10; default 5 |

Returns one text block containing a JSON array:

```json
[{"title": "…", "url": "https://…", "snippet": "…"}]
```

Titles are cut at 500 characters and snippets at 1200. URLs are returned in normalized form. Results without a usable HTTP or HTTPS URL, or with one over 4096 bytes, are dropped before the limit applies. An empty array means no usable results; it does not show whether the search engines answered.

| Message | Meaning |
|---|---|
| `Search query must contain 1 to 2000 characters` | Bad `query` |
| `max_results must be between 1 and 10` | Bad `max_results` |
| `Could not reach the search service` | No answer from the configured endpoint, or too many redirects |
| `The search service redirected to another origin` | A redirect changed the configured endpoint's scheme, host or port. If the endpoint itself redirects, for example from `http` to `https`, set `SCUTTLE_MCP_SEARCH_URL` to the final address |
| `Search service returned HTTP <code>` | Often 403 when JSON output is not enabled |
| `Search service returned invalid JSON` | The endpoint did not return JSON |
| `Search service returned an invalid result list` | The JSON has no `results` array |
| `Response exceeds the size limit` | The search reply was over 20 MB |
| `Could not read the response` | The search reply broke off or timed out |
| `Too many requests are waiting` | 4 searches are in progress and 32 more are waiting; try again later |
| `The request was cancelled` | The client cancelled the call |

## web_fetch

| Parameter | Type | Required | Rules |
|---|---|---|---|
| `url` | string | yes | Page, document or image URL |
| `render_js` | boolean | no | Default `false`. Runs the page in headless Chromium first. |
| `start_index` | integer | no | 0 or more; default 0. Where in the text to start, counting characters from 0 |
| `max_length` | integer | no | 1 to 100000; default 20000. The most characters of text to return |

### Text output

HTML, other text, JSON, XML and PDF text come back as two text blocks. The first is JSON written by the server, which describes the second:

```json
{"url": "https://…", "status": 200, "kind": "text", "start_index": 0, "returned_chars": 19873, "total_chars": 512340, "next_index": 19873}
```

The second block is the text itself, converted or extracted from the page or document, with real line breaks, no JSON around it and nothing added by the server. Everything in it comes from the page or document, including anything that looks like the first block. Read these fields from the first block only.

| Field | Meaning |
|---|---|
| `url` | Final URL after redirects. For rendered pages, the requested URL. |
| `status` | HTTP status, or `null` for rendered pages |
| `kind` | `text`, `pdf` or `rendered_html` |
| `start_index` | Where this window starts |
| `returned_chars` | Characters in the second block |
| `total_chars` | Characters in the whole text, as converted for this call |
| `next_index` | Where the next window starts, or `null` if this window reaches the end |
| `note` | Present only for a PDF without extractable text: it says to use `pdf_page`. There is no OCR |

If there is no text, `total_chars` is 0 and there is **no second block**.

An HTTP error status such as 404 is **not** a tool error here: the body is returned with its status.

### Reading long text

One call returns at most `max_length` characters, 20,000 by default. While `next_index` is not `null`, call again with the same `url` and `render_js`, and `start_index` set to `next_index`. Footnoted link targets of an HTML page are at the end of its text. You can also start near `total_chars` to read only the end.

```json
{"name": "web_fetch", "arguments": {"url": "https://example.com/long-page", "start_index": 19873, "max_length": 20000}}
```

- Characters are Unicode scalar values, so a window never splits a UTF-8 sequence. It can split what looks like one character but is several, such as some emoji or a letter with a combining accent. In text that is not HTML or PDF, each invalid UTF-8 sequence is replaced by U+FFFD, which counts as one character.
- If text follows a window and there is a line feed among the window's last tenth (`max_length` divided by 10, rounded down), the window ends just after the last such line feed. `returned_chars` can therefore be less than `max_length`, so always continue from `next_index`.
- A `start_index` at or past the end is a tool error. For an empty text, 0 is allowed and any other value is an error.
- Nothing is kept between calls. **Each call fetches the page again** and converts the whole of it, under the same limits, however small the window. A page that changes between calls can give windows that overlap or leave gaps; a different `total_chars` shows that it changed, but the same value does not prove that it did not.
- With `render_js`, **each window is a full browser render**, which can take up to 30 seconds and uses one of the 2 child process slots. For a long rendered page, use a large `max_length` rather than many small windows.
- A client may limit how much of a result it shows. A large `max_length` can pass that limit.

**Changed after 0.1.x:** the result used to be one JSON object with `content` and `truncated`. The text is now the second block, `content` and `truncated` are gone, and `next_index` not being `null` means there is more. The default amount of text fell from 100,000 characters to 20,000.

### HTML as text

`web_fetch` converts a response to this form if its media type is `text/html`, `text/xhtml`, `text/xhtml+xml`, `text/html-sandboxed`, `text/x-server-parsed-html`, `text/vnd.turbo-stream.html`, `application/xhtml+xml`, `application/xhtml`, `application/x-xhtml+xml` or `application/vnd.wap.xhtml+xml`. Other textual responses are returned as written. Parameters do not count.

A page without tables is not wrapped. A paragraph, heading or list item is not broken to fit a width, so a line can be very long, and words, URLs and preformatted lines, including rendered plain text, are not split.

A page with any table, including one used only for layout, is wrapped at 100 columns. On such a page, words, URLs and preformatted lines that do not fit are split, both inside and outside tables.

Link targets are listed as numbered footnotes at the end of the text, so on a long page they are in its last windows. The server does not wrap them on either kind of page, but a carriage return or a line separator (U+2028) in a link that is not normalized or resolved can still break its footnote.

For pages that are not rendered, relative links are made absolute against the page's first `<base href>`, ignoring any inside `<noscript>`, or else against the final URL after redirects.

For rendered pages, the final URL is not available. Relative links are made absolute only if that first `<base href>` is itself absolute, such as `https://example.com/docs/`. A relative or protocol-relative base (`docs/`, `//example.com/`), an `http` or `https` base without `//`, and a base that cannot carry relative paths (such as `mailto:`, `data:` or `javascript:`) do not count. Without an absolute base, every link is printed as written.

A link target that is printed as written has any line feed shown as a space, whether or not links are being resolved. Where links are being resolved, absolute links, including `mailto:`, `javascript:` and `data:` links, are printed that way. The exception is that `http` and `https` links containing spaces or control characters are normalized.

A link stays as written if it cannot be resolved, or if it or its result is over 4096 bytes. All links stay as written if the base is over 4096 bytes. For pages that are not rendered, this also applies if the page's URL is over 4096 bytes. Each page has 2,000,000 bytes for resolving or normalizing links, counting the base and the link on each attempt; later links stay as written.

### Image output

PNG, JPEG, GIF and WebP are recognized from their first bytes. The result has a text block with the URL and status, then an MCP image block. Images ignore `start_index` and `max_length`, although an invalid value is still refused.

### Rendered pages

With `render_js: true`, Chromium loads the page and the server converts the resulting HTML to text. The HTTP status and final redirected URL are not available, so relative links are made absolute only if the page has an absolute `<base href>`; otherwise they are left as written. See [HTML as text](#html-as-text). Chromium gets a 10-second virtual time budget. Pages that need clicks or a sign-in will not work. Each call renders the page again, including each window of a long page; see [Reading long text](#reading-long-text).

Every render goes through a filtering proxy. It serves at most 64 connections at once, drops a request header not completed within 10 seconds, and tries at most 8 addresses for a name. Some replies that a browser may accept, such as a status line with two spaces, `ICY` or HTTP/0.9, come back as a 502. The proxy handles one plain-HTTP request per connection and does not relay plain-HTTP connection upgrades. WebSockets go through a tunnel to a checked address. A browser rule is meant to stop WebRTC in a rendered page from resolving hostnames; this was tested with `localhost` only.

With `SCUTTLE_MCP_LOCAL_RENDER=1`, a `localhost`, `127.0.0.1` or `[::1]` URL can be rendered; without it, the call is refused. Such a page can load **only** from those three hosts, so public scripts, fonts and APIs are blocked. See [Security](security.md#rendering-local-pages).

If the browser's request is blocked, for example because a hostname resolves to a private or block-listed address, the block message may come back as page content instead of an error. The proxy answers a failed or timed-out hostname lookup with `Could not fetch the page`. For a plain-HTTP request, that may come back as page content in the same way.

### Errors

| Message | Meaning |
|---|---|
| `Invalid URL` / `URL must be HTTP or HTTPS and must not contain credentials` | Bad `url` |
| `max_length must be between 1 and 100000` | Bad `max_length`. Checked before anything is fetched |
| `failed to deserialize parameters: …` | A parameter has the wrong type, such as a negative or fractional `start_index` |
| `start_index <n> is past the end of the text (<total> characters)` | No text at that position. The page may have changed since the last call. Found only after the page is fetched and converted |
| `Blocked a local, private or block-listed address. …` | See [Security](security.md) |
| `Could not fetch the page` | Network failure, timeout or too many redirects |
| `Could not read the response` | The response broke off |
| `Response exceeds the size limit` | Over 20 MB |
| `Unsupported response content type <type> (HTTP <code>)` / `Unsupported response content type (HTTP <code>)` | Not text, PDF or a supported image. Text means `text/*`, JSON (including JSON Lines) and XML types, including any type ending in `+json`, `+json-seq` or `+xml`, and XHTML. This is decided by the media type, not its parameters. The media type is named, in lower case and without parameters, only if it is a well-formed `type/subtype` of at most 100 characters |
| `HTML page took too long to convert` / `… needs too much memory to convert` / `Could not read the HTML page` | HTML conversion failed |
| `PDF text extraction took too long; …`, `… needs too much memory; …`, `Could not extract PDF text; …` | Try `pdf_page` |
| `No headless browser found. …` | See [Chromium setup](configuration.md#headless-chromium) |
| `SCUTTLE_MCP_BROWSER is not valid Unicode` | The variable's value is not valid text. No other browser is tried |
| `Could not start the browser` / `The browser failed` / `The browser took too long` / `Browser output exceeds the size limit` | Rendering failed |
| `Could not start the browser filtering proxy` | The local proxy could not start |
| `The request was cancelled` | The client cancelled the call |
| `Too many requests are waiting` | 8 requests are in progress and 32 more are waiting; try again later |

## pdf_page

| Parameter | Type | Required | Rules |
|---|---|---|---|
| `url` | string | yes | PDF URL |
| `page` | integer | yes | 1 to 10000, counting from 1 |

Returns a text block naming the page and requested URL, then a PNG image whose longer side is scaled to about 1600 pixels. Unlike `web_fetch`, a non-success HTTP status is an error.

Besides the URL and block messages above:

| Message |
|---|
| `page must be between 1 and 10000` |
| `Could not fetch the PDF` |
| `PDF request returned HTTP <code>` |
| `The response is not a PDF document` |
| `Could not read the response` / `Response exceeds the size limit` |
| `Could not open the PDF document` |
| `PDF page number is out of range` |
| `PDF page dimensions are invalid` / `Could not encode the PDF page image` |
| `PDF page took too long to render` / `PDF page needs too much memory to render` / `PDF page rendering failed` |
| `Too many requests are waiting` |
| `The request was cancelled` |

## Limits

| Limit | Value |
|---|---|
| Download size | 20 MB |
| Text returned by one `web_fetch` call | 20,000 characters by default; `max_length` up to 100,000. The rest can be read with further calls |
| Resolving relative links | 2,000,000 bytes per page |
| HTTP request, including the body | 30 seconds |
| Redirects (HTTP requests made by the server) | 5 |
| HTML to text | 5 seconds, 1 GiB |
| PDF text extraction | 20 seconds, 1 GiB |
| PDF page rendering | 20 seconds, 1 GiB |
| Browser render | 30 seconds; no memory limit |
| Parsing and browser child processes running at once | 2; further jobs wait, and waiting does not count toward their time limit |
| `web_fetch` and `pdf_page` requests in progress at once | 8; up to 32 more wait before downloading, and further calls are refused |
| `web_search` requests in progress at once | 4; up to 32 more wait, and further calls are refused. Waiting does not count toward the 30-second HTTP limit |

The memory limit counts the child's heap allocations. It is not a cap on total process memory. Large, dense HTML can hit it: an 8 MB test page was refused.
